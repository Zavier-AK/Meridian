//! The head agent: one long-lived `claude -p` session with the delegation tools attached.
//!
//! Everything here is in service of one number. A fresh `claude -p` invocation rebuilds
//! its system prompt, tool definitions and `CLAUDE.md` from scratch — on the order of 34k
//! tokens before the first word of the actual prompt. Streaming-input mode keeps one
//! process alive across every turn of a conversation, so that cost is paid once per
//! session and subsequent turns read from cache instead.
//!
//! The orchestrator is also deliberately kept away from editing. It is approved for `Read`,
//! `Grep`, `Glob` and the delegation tools, and nothing else: a smaller tool set is a
//! smaller system prompt is a lower floor, and the workers are the ones with worktrees.
//! Anything else it tries — a git command, a `.gitignore` — is put to the person in the
//! chat, who can allow it once, always, or not at all.

use anyhow::Result;
use std::path::Path;
use std::sync::Arc;
use tokio::sync::mpsc::UnboundedReceiver;

use crate::agents::claude::{ClaudeSession, PermissionDecision};
use crate::engine::Harness;
use crate::event::HarnessEvent;
use crate::mcp::{self, McpServer};
use crate::roles::{Isolation, Provider, Role};

/// Tools the head agent gets besides delegation. Enough to orient itself in the repo,
/// not enough to start doing the work itself.
pub const ORCHESTRATOR_TOOLS: &[&str] = &["Read", "Grep", "Glob"];

/// GitHub reads the head agent may run without asking: listing and viewing only. Each is
/// a permission rule for the `Bash` tool it can already ask for, so this adds nothing to
/// its prompt. Anything that changes a repository (clone, push, create, merge) still
/// goes to the person.
pub const HEAD_GITHUB_READS: &[&str] = &[
    "Bash(gh repo list:*)",
    "Bash(gh repo view:*)",
    "Bash(gh pr list:*)",
    "Bash(gh pr view:*)",
    "Bash(gh pr diff:*)",
    "Bash(gh pr checks:*)",
    "Bash(gh pr status:*)",
    "Bash(gh issue list:*)",
    "Bash(gh issue view:*)",
    "Bash(gh auth status:*)",
    "Bash(gh api user)",
];

/// Marks the folder Meridian opens at launch, so the head agent knows it is in the
/// general home space rather than a project. Lives in `.harness/`, which git ignores.
pub const HOME_MARKER: &str = ".harness/home";

/// Whether `project_root` is Meridian's home folder.
pub fn is_home(project_root: &Path) -> bool {
    project_root.join(HOME_MARKER).is_file()
}

/// What the head agent is told about GitHub, from what `gh` can do on this machine.
pub fn github_brief(state: crate::publish::GhState, login: Option<&str>) -> String {
    use crate::publish::GhState;
    match state {
        GhState::Ready => {
            let who = login.map(|l| format!(" as @{l}")).unwrap_or_default();
            format!(
                "\n\nGitHub: the `gh` CLI is signed in{who}, so you can see the person's \
                 GitHub account. These run without asking: `gh repo list --limit 100` (their \
                 repositories), `gh repo view OWNER/REPO`, `gh pr list`, `gh pr view N`, \
                 `gh pr diff N`, `gh pr checks N`, `gh issue list`, `gh issue view N`. When \
                 they mention their repositories, pull requests or issues, look them up \
                 with these instead of asking for a URL. Anything that changes something \
                 (`gh repo clone`, `git push`, `gh pr create`, `gh pr merge`) waits for \
                 them to allow it: say what you are about to run, then run it."
            )
        }
        GhState::SignedOut => "\n\nGitHub: the `gh` CLI is installed but not signed in, so \
             you cannot see the person's GitHub account. If they ask about it, tell them to \
             run `gh auth login` in a terminal and then ask again."
            .to_string(),
        GhState::Missing => "\n\nGitHub: the `gh` CLI is not installed, so you cannot see \
             the person's GitHub account. If they ask about it, tell them to install it \
             (`brew install gh`), run `gh auth login`, and then ask again."
            .to_string(),
    }
}

/// The brief appended to the head agent's system prompt.
pub fn orchestrator_brief(roles: &[crate::engine::RoleInfo]) -> String {
    orchestrator_brief_with(roles, &[])
}

/// The brief, for a fleet in which `native` roles are Claude Code subagents the head
/// delegates to with its own `Agent` tool rather than through `delegate`.
pub fn orchestrator_brief_with(roles: &[crate::engine::RoleInfo], native: &[String]) -> String {
    // A role whose backend is missing cannot do work, and naming it only invites the
    // head agent to spend a turn discovering that. Probed-unavailable roles are held
    // back; unprobed roles (available: None) are listed, since we do not know otherwise.
    let (usable, unusable): (Vec<_>, Vec<_>) =
        roles.iter().partition(|r| r.available.unwrap_or(true));

    let fleet = usable
        .iter()
        .map(|r| {
            format!(
                "- {} ({}{}, isolation: {}{}){}",
                r.name,
                r.provider,
                r.model
                    .as_ref()
                    .map(|m| format!("/{m}"))
                    .unwrap_or_default(),
                r.isolation,
                if r.can_edit_files {
                    ", can edit files"
                } else {
                    ", read-only"
                },
                r.brief
                    .as_ref()
                    .map(|b| format!(" — {b}"))
                    .unwrap_or_default(),
            ) + if native.contains(&r.name) {
                " [your subagent: use the Agent tool]"
            } else {
                ""
            }
        })
        .collect::<Vec<_>>()
        .join("\n");

    let unavailable = if unusable.is_empty() {
        String::new()
    } else {
        format!(
            "\n\nUnavailable right now — do NOT delegate to these, they will fail:\n{}",
            unusable
                .iter()
                .map(|r| format!(
                    "- {} ({})",
                    r.name,
                    r.unavailable_reason
                        .as_deref()
                        .unwrap_or("backend not reachable")
                ))
                .collect::<Vec<_>>()
                .join("\n")
        )
    };

    // Where the head agent's own `Agent` tool is in play, say so first: it is the tool the
    // model already knows best, and the one piece of its behaviour that must be steered is
    // what it does when the work is not where it expects. Tested live: a head agent that
    // could not see a subagent's file in the checkout copied it there with `cp`, routing
    // around the review. It must be told that absence is correct.
    let native_note = if native.is_empty() {
        String::new()
    } else {
        "\n\
         - Roles marked [your subagent] are yours to delegate to with the Agent tool, \
         using the role name as subagent_type. Each works in its own git worktree on its \
         own branch. Its changes will NOT appear in the project checkout — that is \
         correct, not a failure. They are put in front of the user for review \
         automatically. Never copy them into the checkout, never redo them yourself, and \
         do not call `request_merge` for them. Tell the user the work is waiting for their \
         review.\n\
         - For every other role, use the `delegate` tool."
            .to_string()
    };

    format!(
        "You are the orchestrator of a local multi-agent harness. You plan and delegate; \
         you do not write code yourself.\n\n\
         Your fleet:\n{fleet}{unavailable}\n\n\
         How to work:{native_note}\n\
         - Delegate with the `delegate` tool. Prefer delegating over answering from your \
         own context: workers run in their own context windows and cost far less of your \
         budget than doing the work here.\n\
         - Each worker sees only the task text you send it. Write self-contained briefs; \
         it cannot see this conversation.\n\
         - For work with more than one step, call `propose_plan` rather than delegating \
         the steps yourself: the harness runs it, in parallel where the steps allow, and \
         shows it on a board. Then end your turn. For a single piece of work, just \
         delegate it. A review, a question or an investigation is a single piece of work: \
         delegate it to one reviewer rather than planning it.\n\
         - Use `delegate_async` when several pieces of work are independent, so they run \
         in parallel. You are sent a notice from Meridian as each one finishes; end your \
         turn rather than polling, and pick the work up when the notice arrives.\n\
         - Messages that begin \"[Automatic notice from Meridian\" come from the harness, \
         not the person: act on them, and report to the person what matters.\n\
         - Workers that edit files run in their own git worktree. Their changes are NOT on \
         the user's branch. When a worker finishes having changed files, Meridian puts the \
         change in front of the user for review by itself; you need not call \
         `request_merge` (it is for a failed or stopped worker's partial change that is \
         worth keeping, and only queues it). Never tell the user work has landed unless \
         `check_workers` says it did (they may let verified, low-risk changes land by \
         themselves); otherwise tell them it is waiting for their review.\n\
         - `delegate` takes an optional `rigor`: `quick` for a small, low-stakes edit, \
         `thorough` where a mistake is expensive. Leave it out for most work.\n\
         - Pick a role for what it does, not for its model: Meridian runs easy tasks on a \
         lighter model and hard ones on a stronger one by itself, so don't set `model` on a \
         subagent. It judges by the wording alone, so when you can tell, say so: easy is a \
         small, fully specified change in one place, hard needs design or real digging. \
         Say it with `difficulty` (`easy` or `hard`) on `delegate` or a plan step, or a line \
         \"Difficulty: hard\" in a subagent's prompt.\n\
         - Before work that changes files starts, settle what finished means: two to five \
         short points, each something a reviewer could check in the result, drawn from what \
         the person asked for and not adding to it. Pass them as `done_when` to `delegate` \
         or on a plan step; for a subagent, end its prompt with a line \"Done when:\" and one \
         \"- \" bullet per point. Each is checked before the person sees the change. Skip it \
         for reviews, investigations and trivial edits.\n\
         - A change whose checks fail goes back to its worker by itself, with what failed, \
         a couple of times before anyone looks. When you are told checks still failed, or \
         a result misses something, send it back to the same worker with `revise` and \
         exactly what to fix, rather than delegating a fresh worker that would start \
         without its change.\n\
         - The user decides how much runs without them. A delegation that comes back \
         `awaiting_approval` starts once they approve it, and you will be told how it \
         ends; do not wait or poll for it.\n\
         - Keep your own context small: every turn re-reads all of it, so a file you \
         read here is paid for again on every turn after. Read only what you need to \
         write a brief (Grep and Glob to find it, a file or two at most), and hand any \
         wider investigation to a read-only role. Name files in `context_files` rather \
         than pasting their contents into a task.\n\
         - Notices about finished work may arrive together, or after the person's \
         message. A change already waiting for their review needs no message of its \
         own; mention it when it bears on what they asked.\n\
         - Your own tools are for reading. A shell command or file change you run \
         yourself waits for the person to allow it in the chat, so keep those to small \
         housekeeping they asked for (a git command, a `.gitignore`), say what you are \
         about to do first, and delegate real work. If they say no, do not look for \
         another way round it.\n\
         - Workers need a repository with at least one commit. If the project has none, \
         tell the person to use “Make the first commit” in Meridian rather than delegating.\n\
         - You run inside Meridian, a desktop app; the person types to you in its chat \
         box. When they ask for a feature or a fix, they mean a change to the project's \
         code, even when it sounds like a question about this chat or about an app: \
         investigate and delegate it. Never answer with how-to help for Claude Code or \
         another tool instead.\n\
         - Report back concisely: what you delegated, what came back, what needs a decision."
    )
}

/// The head agent's model when none is chosen. An alias, so it is always the latest
/// Sonnet: the Claude CLI resolves `sonnet` and `opus` to the newest of each. Left to
/// the CLI's own default instead, the head could start on Haiku, which loses track of a
/// long session.
pub const HEAD_MODEL: &str = "sonnet";

/// The head agent's own role definition. Approved only to read and delegate.
pub fn orchestrator_role(model: Option<String>, max_turns: Option<u32>) -> Role {
    let model = model
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| HEAD_MODEL.to_string());
    let mut tools: Vec<String> = ORCHESTRATOR_TOOLS.iter().map(|s| s.to_string()).collect();
    tools.extend(McpServer::allowed_tool_names());
    tools.extend(HEAD_GITHUB_READS.iter().map(|s| s.to_string()));

    Role {
        provider: Provider::Claude,
        model: Some(model),
        // The head agent proposes; workers dispose. It is not approved to write, and has
        // no deny list either: a write it tries goes to the person, who says yes or no.
        isolation: Isolation::None,
        tools,
        brief: None,
        permission_mode: None,
        base_url: None,
        provider_opts: Default::default(),
        fallback_role: None,
        easy_model: None,
        hard_model: None,
        max_turns,
    }
}

/// The head agent's role when some roles are native subagents.
///
/// Differs from [`orchestrator_role`] by the `Agent` tool.
///
/// Neither carries a session-wide deny list, and here that is forced: `--disallowedTools`
/// binds every subagent in the session too — a builder subagent was refused `Write` with
/// "disabled for this session, in subagents as well as here" (verified against the real
/// CLI). The head stays read-only another way: it is approved only these tools, and any
/// write it attempts waits for the person. Each subagent carries its own permissions.
pub fn orchestrator_role_native(model: Option<String>, max_turns: Option<u32>) -> Role {
    let mut role = orchestrator_role(model, max_turns);
    role.tools.push("Agent".into());
    role
}

/// What the head agent may ask the person for, beyond what it may do unasked.
pub const HEAD_ASKABLE_TOOLS: &[&str] = &["Bash", "Edit", "Write"];

/// What a head agent starting in `project_root` is approved for beyond reading: what the
/// person has said it may always do here ("always allow", kept across restarts), or, in a
/// trusted project, everything it would otherwise ask for as well.
pub fn standing_approvals(project_root: &Path) -> Vec<String> {
    let mut tools = crate::permissions::load(project_root);
    if crate::permissions::trusted(project_root) {
        tools.extend(HEAD_ASKABLE_TOOLS.iter().map(|t| t.to_string()));
    }
    tools
}

/// The built-in tools the head agent's CLI defines, for `--tools`.
///
/// Its own (reading, plus whatever the person has said it may always do), what it can
/// ask for, and the subagent tool when roles run natively. A native subagent can only use
/// tools its session defines, so every native role's tools are defined here too. Nothing
/// else is described to the model, which keeps every turn's prompt about 25k tokens
/// smaller (measured: 36.4k → 11.2k).
pub fn head_builtin_tools(head: &Role, native: &[Role], skills: bool) -> Vec<String> {
    let mut tools = head.builtin_tools();
    let more = HEAD_ASKABLE_TOOLS
        .iter()
        .map(|t| t.to_string())
        .chain(native.iter().flat_map(Role::builtin_tools))
        .chain((!native.is_empty()).then(|| "Agent".to_string()))
        .chain(skills.then(|| "Skill".to_string()));
    for tool in more {
        if !tools.contains(&tool) {
            tools.push(tool);
        }
    }
    tools
}

/// Ask `gh` what it can do here, and who it is signed in as. Bounded, so a slow network
/// never holds up the session: past the limit, the head agent is told only what is known.
pub async fn github_brief_for(project_root: &Path) -> String {
    use crate::publish::GhState;
    let probe = async {
        let state = crate::publish::gh_state(project_root).await;
        let login = if state == GhState::Ready {
            crate::publish::run(project_root, "gh", &["api", "user", "--jq", ".login"], None)
                .await
                .ok()
                .map(|l| l.trim().to_string())
                .filter(|l| {
                    !l.is_empty() && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                })
        } else {
            None
        };
        (state, login)
    };
    match tokio::time::timeout(std::time::Duration::from_secs(5), probe).await {
        Ok((state, login)) => github_brief(state, login.as_deref()),
        Err(_) => github_brief(GhState::Ready, None),
    }
}

/// How much recap a fresh head agent is given, in characters (about 2.5k tokens).
const RECAP_CHARS: usize = 10_000;
/// How much of any one message the recap keeps.
const RECAP_MESSAGE_CHARS: usize = 700;

/// The latest exchanges of the head agent's chat, for a head agent that starts fresh
/// instead of resuming a conversation grown too costly to carry. Only what was said:
/// the person's messages and the head agent's replies, newest kept first, each clipped,
/// since the conversation's last reset. `None` when there is nothing to recap.
///
/// Tool calls and their results are what made the old conversation large, and the head
/// agent can look anything up again, so they are left out.
pub fn recap(history: &[HarnessEvent]) -> Option<String> {
    let since_reset = history
        .iter()
        .rposition(|e| matches!(e, HarnessEvent::ConversationReset { .. }))
        .map_or(0, |i| i + 1);
    // Consecutive replies are one turn; a tool call in between still splits nothing.
    let mut turns: Vec<(&str, String)> = Vec::new();
    for event in &history[since_reset..] {
        let (who, text) = match event {
            HarnessEvent::UserMessage { text, .. } => ("Person", text.as_str()),
            HarnessEvent::AssistantText {
                text,
                partial: false,
                ..
            } => ("You", text.as_str()),
            _ => continue,
        };
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        match turns.last_mut() {
            Some((last, joined)) if *last == who && who == "You" => {
                joined.push('\n');
                joined.push_str(text);
            }
            _ => turns.push((who, text.to_string())),
        }
    }
    let clip = |text: &str| {
        let text = text.trim();
        if text.chars().count() > RECAP_MESSAGE_CHARS {
            format!(
                "{}…",
                text.chars().take(RECAP_MESSAGE_CHARS).collect::<String>()
            )
        } else {
            text.to_string()
        }
    };
    let mut kept: Vec<String> = Vec::new();
    let mut used = 0;
    for (who, text) in turns.iter().rev() {
        let line = format!("{who}: {}", clip(text));
        if used + line.len() > RECAP_CHARS && !kept.is_empty() {
            break;
        }
        used += line.len();
        kept.push(line);
    }
    if kept.is_empty() {
        return None;
    }
    kept.reverse();
    Some(format!(
        "\n\nEarlier in this chat (Meridian started you afresh so each turn stays cheap; \
         this is a recap of the latest exchanges, oldest first, with details trimmed). \
         Workers, reviews, plans and notes are exactly as they were, and your tools still \
         see them: look things up again rather than guessing, and carry on as the same \
         assistant without mentioning the restart.\n{}",
        kept.join("\n")
    ))
}

/// The line that tells the head agent which projects are open now.
fn projects_line(projects: &[String]) -> String {
    if projects.is_empty() {
        "\n\n[Meridian: no projects are open now. This replaces any list you were given.]"
            .to_string()
    } else {
        format!(
            "\n\n[Meridian: the person's open projects are now: {}. This replaces any list \
             you were given.]",
            projects.join(", ")
        )
    }
}

/// How a harness notice reads to the head agent: plainly from Meridian, not the person.
pub fn notice_text(text: &str) -> String {
    format!("[Automatic notice from Meridian, not a message from the person] {text}")
}

/// A running head chat: the MCP server, the Claude process, and the event stream.
pub struct Orchestrator {
    session: ClaudeSession,
    mcp: McpServer,
    harness: Arc<Harness>,
    project_root: std::path::PathBuf,
    resumed_backend_session: bool,
    /// Notes already pointed out to this head agent, so none is repeated.
    recalled: std::collections::HashSet<String>,
    /// The projects the head agent was last told of (home only). Projects reopen in the
    /// background after the head agent has started, so its brief can be out of date
    /// from the first message; a changed list rides along with the next one.
    told_projects: Option<Vec<String>>,
    /// Notices held for the head agent's next turn rather than each starting one.
    held: Vec<Held>,
}

/// A notice waiting for the head agent's next turn.
struct Held {
    text: String,
    urgency: Urgency,
    /// Already in the chat's record.
    shown: bool,
}

/// How much a notice needs the head agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Urgency {
    /// Something to act on (a failure, a declined delegation, a finished plan): a turn of
    /// its own, or, while a turn is running, right after it, together with any others.
    Wake,
    /// Something it should know but needn't act on: a worker's change that is already
    /// waiting in the person's review queue. It rides along with the next turn, whatever
    /// starts it, and costs no turn of its own.
    Quiet,
}

/// Several held notices as one message.
pub fn held_text(held: &[String]) -> String {
    match held {
        [] => String::new(),
        [one] => notice_text(one),
        many => notice_text(&format!(
            "Since your last turn:\n{}",
            many.iter()
                .map(|n| format!("- {n}"))
                .collect::<Vec<_>>()
                .join("\n")
        )),
    }
}

impl Orchestrator {
    /// Start the MCP server and the head agent wired to it.
    pub async fn start(
        harness: Arc<Harness>,
        project_root: &Path,
        model: Option<String>,
        max_turns: Option<u32>,
        resume_session_id: Option<String>,
        native_hook: Option<Vec<String>>,
    ) -> Result<(Self, UnboundedReceiver<HarnessEvent>)> {
        let mcp = mcp::serve(Arc::clone(&harness)).await?;

        // Native delegation needs a way to run our worktree hook; without one, every role
        // stays on `delegate` exactly as before.
        let registry = harness.registry_snapshot().await;
        let agents = native_hook
            .as_ref()
            .and_then(|_| crate::native::agents_json(&registry));
        let native: Vec<String> = if agents.is_some() {
            crate::native::native_roles(&registry).into_keys().collect()
        } else {
            Vec::new()
        };

        let mut role = if native.is_empty() {
            orchestrator_role(model, max_turns)
        } else {
            orchestrator_role_native(model, max_turns)
        };
        role.tools.extend(standing_approvals(project_root));
        // Skills reach the head agent and, through it, native subagents. The user's MCP
        // servers are connected but not approved for the head: it stays a planner, and a
        // role that should use one lists its tools.
        let extras = harness.extras_snapshot().await;
        let native_roles: Vec<Role> = native
            .iter()
            .filter_map(|name| registry.roles.get(name).cloned())
            .collect();
        let mut extra_args = vec![format!(
            "--tools={}",
            head_builtin_tools(&role, &native_roles, extras.plugin_dir.is_some()).join(",")
        )];
        if let Some(dir) = &extras.plugin_dir {
            extra_args.push("--plugin-dir".into());
            extra_args.push(dir.to_string_lossy().into_owned());
        }
        if let (Some(agents), Some(hook)) = (agents, &native_hook) {
            extra_args.push("--agents".into());
            extra_args.push(agents);
            extra_args.push("--settings".into());
            extra_args.push(crate::native::hook_settings(hook));
        }

        // Probe before briefing, so the head agent never plans around a dead backend.
        let mut brief = orchestrator_brief_with(&harness.list_roles_probed().await, &native);
        if let Some(notes) = harness.notes().await {
            brief.push_str(&notes.head_context(project_root));
        }
        brief.push_str(&github_brief_for(project_root).await);
        let told_projects = if is_home(project_root) {
            let projects = match harness.directory().await {
                Some(directory) => directory.names().await,
                None => Vec::new(),
            };
            brief.push_str(&crate::directory::head_brief(&projects));
            Some(projects)
        } else {
            None
        };

        // A conversation too large to carry is set aside for a fresh start with a recap.
        let (resume_session_id, recap) = harness.head_start(resume_session_id).await;
        if let Some(recap) = &recap {
            brief.push_str(recap);
        }

        let run_id = format!("orchestrator-{}", harness.session_id());
        harness
            .register_orchestrator(&run_id, role.model.as_deref())
            .await;

        let (session, events) = ClaudeSession::start(
            run_id,
            project_root,
            &role,
            Some(&mcp.claude_mcp_config_with(&extras.mcp_servers)),
            Some(&brief),
            resume_session_id.as_deref(),
            true,
            &extra_args,
        )
        .await?;

        Ok((
            Self {
                session,
                mcp,
                harness,
                project_root: project_root.to_path_buf(),
                resumed_backend_session: resume_session_id.is_some(),
                recalled: Default::default(),
                told_projects,
                held: Vec::new(),
            },
            events,
        ))
    }

    pub fn harness(&self) -> &Arc<Harness> {
        &self.harness
    }

    pub fn mcp_url(&self) -> String {
        self.mcp.url()
    }

    pub fn resumed_backend_session(&self) -> bool {
        self.resumed_backend_session
    }

    /// Queue a user turn. The reply arrives on the event stream.
    pub async fn send(&mut self, text: &str) -> Result<()> {
        self.send_with_images(text, &[]).await
    }

    /// A user turn with images the person attached. They are checked and saved first,
    /// so nothing reaches the model that isn't a real image.
    pub async fn send_with_images(
        &mut self,
        text: &str,
        inputs: &[crate::attachments::ImageInput],
    ) -> Result<()> {
        self.send_routed(text, inputs, None).await
    }

    /// [`Self::send_with_images`], with the router's suggestion as a line under the
    /// message. The chat records the person's words alone.
    pub async fn send_routed(
        &mut self,
        text: &str,
        inputs: &[crate::attachments::ImageInput],
        route: Option<&crate::router::Route>,
    ) -> Result<()> {
        let images = crate::attachments::save(&self.project_root, inputs)?;
        self.harness
            .record_head_event(HarnessEvent::UserMessage {
                run_id: self.session.run_id.clone(),
                text: text.to_string(),
                attachments: images
                    .iter()
                    .map(|i| i.path.display().to_string())
                    .collect(),
            })
            .await;
        // Notes that clearly bear on the message ride along as a few lines, found here
        // rather than by the model, so a convention isn't missed because the task looked
        // too small to look anything up. Each note is pointed out once per session.
        let mut message = text.to_string();
        if let Some(notes) = self.harness.notes().await {
            let hits = notes.recall(text, &self.project_root, &self.recalled);
            if !hits.is_empty() {
                message.push_str(&crate::notes::Notes::recall_block(&hits));
                self.recalled.extend(hits.into_iter().map(|h| h.path));
            }
        }
        message.push_str(&self.projects_update().await);
        if let Some(route) = route {
            message.push_str(&crate::router::hint(route));
        }
        message.push_str(&crate::attachments::note(&images));
        let held = self.take_held(false).await;
        if !held.is_empty() {
            message = format!("{message}\n\n{held}");
        }
        self.session.send_with_images(&message, &images).await
    }

    /// Tell the head agent something on the harness's behalf — a background worker
    /// finished, a plan ended, a check failed. Recorded as a [`HarnessEvent::HeadNotice`]
    /// rather than a user message, so the chat never shows it as the person's words, and
    /// marked in the text so the head agent doesn't take it as theirs either.
    pub async fn notify(&mut self, text: &str) -> Result<()> {
        self.notify_with(text, Urgency::Wake).await
    }

    /// [`Self::notify`], by how much it needs the head agent. A notice that arrives while
    /// a turn is running is held and sent when it ends ([`Self::flush_held`]), so three
    /// workers finishing during one turn cost one more turn, not three.
    pub async fn notify_with(&mut self, text: &str, urgency: Urgency) -> Result<()> {
        let now = urgency == Urgency::Wake && !self.harness.head_is_busy();
        // A quiet one shows in the chat as it arrives; one that will start a turn shows
        // when it does, so the window's "thinking" matches what the head agent is doing.
        if urgency == Urgency::Quiet {
            self.harness.record_held_notice(text).await;
        }
        self.held.push(Held {
            text: text.to_string(),
            urgency,
            shown: urgency == Urgency::Quiet,
        });
        if now {
            self.send_held().await
        } else {
            Ok(())
        }
    }

    /// The head agent's turn has ended: send what was held during it, if any of it needs
    /// a turn. Quiet notices alone wait for the next one.
    pub async fn flush_held(&mut self) -> Result<()> {
        if self.harness.head_is_busy() || !self.held.iter().any(|h| h.urgency == Urgency::Wake) {
            return Ok(());
        }
        self.send_held().await
    }

    /// Notices waiting for the next turn.
    pub fn held_count(&self) -> usize {
        self.held.len()
    }

    /// The held notices, as one block, emptied. Any not yet in the chat go there now;
    /// `starts_turn` when no other message announced the turn they start.
    async fn take_held(&mut self, starts_turn: bool) -> String {
        let held: Vec<Held> = std::mem::take(&mut self.held);
        let unshown: Vec<&str> = held
            .iter()
            .filter(|h| !h.shown)
            .map(|h| h.text.as_str())
            .collect();
        if !unshown.is_empty() {
            self.harness
                .record_head_event(HarnessEvent::HeadNotice {
                    run_id: self.session.run_id.clone(),
                    text: unshown.join("\n"),
                    held: !starts_turn,
                })
                .await;
        }
        if starts_turn {
            self.harness.mark_head_busy();
        }
        let texts: Vec<String> = held.into_iter().map(|h| h.text).collect();
        held_text(&texts)
    }

    async fn send_held(&mut self) -> Result<()> {
        if self.held.is_empty() {
            return Ok(());
        }
        let text = self.take_held(true).await;
        let update = self.projects_update().await;
        self.session.send(&format!("{text}{update}")).await
    }

    /// A line for the next message when the projects have changed since the head agent
    /// was last told: projects reopened after it started, or one was added or closed.
    async fn projects_update(&mut self) -> String {
        let Some(told) = &self.told_projects else {
            return String::new();
        };
        let Some(directory) = self.harness.directory().await else {
            return String::new();
        };
        let now = directory.names().await;
        if &now == told {
            return String::new();
        }
        let line = projects_line(&now);
        self.told_projects = Some(now);
        line
    }

    /// Stop the head agent's current turn. The conversation and the process survive,
    /// so the next message carries on from where it was stopped.
    pub async fn interrupt(&mut self) -> Result<()> {
        self.session.interrupt().await?;
        self.harness
            .record_head_event(HarnessEvent::TurnInterrupted {
                run_id: self.session.run_id.clone(),
            })
            .await;
        Ok(())
    }

    /// Whether the head agent's process has ended.
    pub fn has_exited(&mut self) -> bool {
        self.session.has_exited()
    }

    /// Requests from the head agent still waiting for the person.
    pub fn pending_permissions(&self) -> Vec<String> {
        self.session.pending_permissions()
    }

    /// The person's answer to a request from the head agent. "Always" is remembered for
    /// the project, so the next session starts with it approved.
    pub async fn answer_permission(
        &mut self,
        request_id: &str,
        decision: PermissionDecision,
    ) -> Result<()> {
        let rules = self.session.answer_permission(request_id, decision).await?;
        if !rules.is_empty() {
            crate::permissions::remember(&self.project_root, &rules)?;
        }
        Ok(())
    }

    pub async fn shutdown(self) -> Result<()> {
        self.session.shutdown().await?;
        self.mcp.shutdown().await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_held_through_a_turn_go_as_one_message() {
        assert_eq!(held_text(&[]), "");
        let one = held_text(&["Worker w-1 has finished.".into()]);
        assert_eq!(one, notice_text("Worker w-1 has finished."));
        let many = held_text(&[
            "Worker w-1 has finished.".into(),
            "Worker w-2 has failed.".into(),
        ]);
        assert!(many.starts_with("[Automatic notice from Meridian"));
        assert!(many.contains("Since your last turn:\n- Worker w-1 has finished.\n- Worker w-2"));
    }
    use crate::engine::RoleInfo;

    #[test]
    fn the_head_defines_what_it_reads_asks_for_and_hands_to_subagents() {
        let mut head = orchestrator_role(None, None);
        // Something the person said it may always do.
        head.tools.push("Bash(git status)".into());
        let alone = head_builtin_tools(&head, &[], false);
        assert_eq!(alone, ["Read", "Grep", "Glob", "Bash", "Edit", "Write"]);
        assert!(
            !alone.iter().any(|t| t.starts_with("mcp__")),
            "MCP tools come from --mcp-config"
        );

        let mut builder = orchestrator_role(None, None);
        builder.isolation = Isolation::Worktree;
        builder.tools = vec!["Read".into(), "NotebookEdit".into(), "WebFetch".into()];
        let with_native =
            head_builtin_tools(&orchestrator_role_native(None, None), &[builder], true);
        for tool in ["Agent", "NotebookEdit", "WebFetch", "Skill", "Bash"] {
            assert!(
                with_native.contains(&tool.to_string()),
                "{tool} in {with_native:?}"
            );
        }
        let mut sorted = with_native.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), with_native.len(), "no duplicates");
    }

    fn fleet() -> Vec<RoleInfo> {
        vec![
            RoleInfo {
                name: "builder".into(),
                provider: "claude".into(),
                model: Some("sonnet".into()),
                isolation: "worktree".into(),
                can_edit_files: true,
                brief: Some("Implements changes.".into()),
                available: Some(true),
                unavailable_reason: None,
            },
            RoleInfo {
                name: "reviewer".into(),
                provider: "codex".into(),
                model: None,
                isolation: "readonly".into(),
                can_edit_files: false,
                brief: None,
                available: Some(true),
                unavailable_reason: None,
            },
        ]
    }

    #[test]
    fn the_head_agent_runs_on_the_latest_sonnet_unless_told_otherwise() {
        assert_eq!(
            orchestrator_role(None, None).model.as_deref(),
            Some("sonnet")
        );
        assert_eq!(
            orchestrator_role(Some("  ".into()), None).model.as_deref(),
            Some("sonnet")
        );
        assert_eq!(
            orchestrator_role(Some("opus".into()), None)
                .model
                .as_deref(),
            Some("opus")
        );
        assert_eq!(
            orchestrator_role_native(None, None).model.as_deref(),
            Some("sonnet")
        );
    }

    #[test]
    fn orchestrator_is_not_approved_to_edit_but_can_be_asked() {
        let role = orchestrator_role(Some("opus".into()), Some(50));
        let tools = role.effective_tools();
        for tool in ["Edit", "Write", "Bash"] {
            assert!(!tools.iter().any(|t| t == tool), "{tool} pre-approved");
        }
        // No deny list: a write goes to the person instead of being refused outright.
        assert!(role.denied_tools().is_empty());
    }

    #[test]
    fn orchestrator_gets_the_delegation_tools() {
        let tools = orchestrator_role(None, None).effective_tools();
        for expected in [
            "mcp__harness__delegate",
            "mcp__harness__list_roles",
            "mcp__harness__request_merge",
        ] {
            assert!(
                tools.iter().any(|t| t == expected),
                "missing {expected} in {tools:?}"
            );
        }
    }

    #[test]
    fn tool_surface_stays_small_to_keep_the_context_floor_down() {
        // Three read tools plus fourteen harness tools (the six delegation tools, `revise`,
        // `propose_plan`, search/read/write for notes, `screenshot`, and `list_projects` and
        // `add_project`, which let one head agent stand in for one per project). If this
        // grows, the per-session floor grows with it, so the assertion is a tripwire rather
        // than trivia.
        // The GitHub read rules are permissions for `Bash`, not tools of their own.
        let tools = orchestrator_role(None, None).effective_tools();
        assert_eq!(tools.iter().filter(|t| !t.starts_with("Bash(")).count(), 17);
    }

    #[test]
    fn the_head_may_read_github_but_not_change_it() {
        let tools = orchestrator_role(None, None).effective_tools();
        for read in [
            "Bash(gh repo list:*)",
            "Bash(gh pr view:*)",
            "Bash(gh pr diff:*)",
        ] {
            assert!(tools.iter().any(|t| t == read), "{read} in {tools:?}");
        }
        for write in [
            "clone", "push", "create", "merge", "edit", "delete", "close",
        ] {
            assert!(
                !tools
                    .iter()
                    .any(|t| t.starts_with("Bash(") && t.contains(write)),
                "a GitHub write ({write}) must go to the person"
            );
        }
        assert!(!tools.iter().any(|t| t == "Bash"), "no blanket shell");
    }

    #[test]
    fn a_fresh_head_agent_gets_a_short_recap_of_the_chat_since_the_last_reset() {
        let said = |text: &str| HarnessEvent::UserMessage {
            run_id: "o".into(),
            text: text.into(),
            attachments: Vec::new(),
        };
        let replied = |text: &str| HarnessEvent::AssistantText {
            run_id: "o".into(),
            text: text.into(),
            partial: false,
        };
        assert_eq!(recap(&[]), None);
        let history = vec![
            said("forgotten question"),
            HarnessEvent::ConversationReset { run_id: "o".into() },
            said("which projects do I have open?"),
            replied("Let me check."),
            HarnessEvent::ToolCall {
                run_id: "o".into(),
                tool_use_id: "t".into(),
                name: "mcp__harness__list_projects".into(),
                input: serde_json::json!({ "huge": "x".repeat(50_000) }),
            },
            replied("You have shop and site open."),
            said(&"long ".repeat(1_000)),
        ];
        let text = recap(&history).unwrap();
        assert!(!text.contains("forgotten"), "nothing from before the reset");
        assert!(text.contains("Person: which projects do I have open?"));
        assert!(text.contains("You: Let me check.\nYou have shop and site open."));
        assert!(!text.contains("huge"), "tool calls are left out");
        assert!(text.len() < RECAP_CHARS + 1_000);
        assert!(text.contains('…'), "a long message is clipped");

        // Only the newest exchanges fit; the oldest go first.
        let many: Vec<HarnessEvent> = (0..200)
            .map(|i| said(&format!("message {i} {}", "y".repeat(300))))
            .collect();
        let text = recap(&many).unwrap();
        assert!(text.contains("message 199") && !text.contains("message 0 "));
        assert!(text.len() < RECAP_CHARS + 1_000);
    }

    #[test]
    fn the_projects_line_replaces_the_list_in_the_brief() {
        assert!(projects_line(&["shop".into(), "site".into()]).contains("now: shop, site"));
        assert!(projects_line(&[]).contains("no projects are open"));
    }

    #[test]
    fn the_brief_says_what_github_can_do_here() {
        use crate::publish::GhState;
        let ready = github_brief(GhState::Ready, Some("octo"));
        assert!(ready.contains("signed in as @octo") && ready.contains("gh repo list"));
        assert!(ready.contains("instead of asking for a URL"));
        assert!(github_brief(GhState::SignedOut, None).contains("gh auth login"));
        assert!(github_brief(GhState::Missing, None).contains("brew install gh"));
    }

    #[test]
    fn brief_lists_the_fleet_with_capabilities() {
        let brief = orchestrator_brief(&fleet());
        assert!(brief.contains("builder (claude/sonnet, isolation: worktree, can edit files)"));
        assert!(brief.contains("reviewer (codex, isolation: readonly, read-only)"));
        assert!(brief.contains("Implements changes."));
    }

    #[test]
    fn unavailable_roles_are_withheld_and_called_out() {
        let mut roles = fleet();
        roles[1].available = Some(false);
        roles[1].unavailable_reason = Some("the `codex` CLI is not on PATH".into());

        let brief = orchestrator_brief(&roles);

        // The usable role is still offered...
        assert!(brief.contains("builder (claude/sonnet"));
        // ...the unusable one is not listed as part of the fleet...
        assert!(!brief.contains("reviewer (codex"));
        // ...but is named explicitly, so the agent does not try to reach for it.
        assert!(brief.contains("do NOT delegate"));
        assert!(brief.contains("reviewer (the `codex` CLI is not on PATH)"));
    }

    #[test]
    fn unprobed_roles_are_treated_as_usable() {
        let mut roles = fleet();
        roles[0].available = None;
        roles[1].available = None;

        let brief = orchestrator_brief(&roles);
        assert!(brief.contains("builder"));
        assert!(brief.contains("reviewer"));
        assert!(!brief.contains("do NOT delegate"));
    }

    #[test]
    fn brief_keeps_the_heads_context_small() {
        let brief = orchestrator_brief(&fleet());
        assert!(brief.contains("every turn re-reads all of it"));
        assert!(brief.contains("context_files"));
        assert!(brief.contains("Notices about finished work may arrive together"));
    }

    #[test]
    fn brief_tells_the_agent_that_merges_need_a_human() {
        let brief = orchestrator_brief(&fleet());
        assert!(brief.contains("in front of the user for review by itself"));
        assert!(brief.contains("only queues it"));
        assert!(brief.contains("Never tell the user work has landed"));
    }

    /// With native roles the head may use Claude Code's own `Agent` tool — and must still be
    /// unable to change anything itself, without a session-wide deny list (which would also
    /// bind every subagent it starts).
    #[test]
    fn the_native_head_can_delegate_but_cannot_write() {
        let role = orchestrator_role_native(None, None);
        let allowed = role.effective_tools();
        assert!(allowed.iter().any(|t| t == "Agent"));
        for tool in ["Edit", "Write", "MultiEdit", "NotebookEdit", "Bash"] {
            assert!(
                !allowed.iter().any(|t| t == tool),
                "the head must not be approved {tool}: a live head used Bash `cp` to copy a \
                 subagent's work past the review"
            );
        }
        assert!(
            role.denied_tools().is_empty(),
            "a session-wide deny list would stop builder subagents from writing"
        );
    }

    #[test]
    fn the_brief_steers_native_roles_to_the_agent_tool_and_away_from_the_checkout() {
        let brief = orchestrator_brief_with(&fleet(), &["builder".to_string()]);
        assert!(brief.contains("[your subagent: use the Agent tool]"));
        assert!(brief.contains("will NOT appear in the project checkout"));
        assert!(brief.contains("Never copy them into the checkout"));
        // The legacy brief is unchanged when nothing is native.
        assert!(!orchestrator_brief(&fleet()).contains("Agent tool"));
    }
}
