//! Routing: deciding, before the head agent sees a message, what kind of work it is.
//!
//! Plain rules go first: they are instant, free and always give the same answer. What
//! they can't settle goes to a small, cheap model (the newest Haiku, through the `claude`
//! CLI on the subscription) that must answer in a fixed JSON shape. The result is a
//! suggestion, never an order: the head agent sees it as a line under the message and can
//! disagree. A quick question can go to the side chat instead, so it never costs the head
//! agent context.
//!
//! The model step sits behind [`Decider`], so another one (a local model, a hosted
//! decision model) can replace Haiku without touching the rules or the callers.

use crate::agents::{self, WorkerSpec};
use crate::roles::{Isolation, Provider, Role};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;

/// What kind of work a message is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lane {
    /// A quick question that needs an answer, not work: the side chat can take it.
    Question,
    /// The head agent's own work: planning, writing, email, research, web tasks.
    General,
    /// Software work for the workers: build, fix, test, review.
    Build,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Risk {
    Low,
    Medium,
    High,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Rules,
    Model,
}

/// A routing decision.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Route {
    pub lane: Lane,
    /// The role suggested for Build work, when one fits.
    pub role: Option<String>,
    pub risk: Risk,
    /// A few words on why, for the person and the head agent.
    pub reason: String,
    pub source: Source,
    /// How long the decision took, in milliseconds.
    #[serde(default)]
    pub millis: u64,
    /// What the model's decision cost, for the usage meter. Nothing for the rules.
    #[serde(skip)]
    pub usage: Option<(crate::event::Usage, Option<f64>)>,
}

/// A role the router may suggest: its name, and what it is for.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoleBrief {
    pub name: String,
    #[serde(default)]
    pub brief: Option<String>,
}

// ---------------------------------------------------------------- rules

const BUILD_WORDS: &[&str] = &[
    "fix",
    "bug",
    "refactor",
    "implement",
    "add a test",
    "write a test",
    "tests",
    "failing",
    "compile",
    "build error",
    "stack trace",
    "migration",
    "endpoint",
    "function",
    "component",
    "deploy",
    "merge",
    "pull request",
    "branch",
    "lint",
    "typecheck",
    "crash",
    "regression",
];
const GENERAL_WORDS: &[&str] = &[
    "email",
    "draft",
    "reply to",
    "tweet",
    "post on",
    "linkedin",
    "newsletter",
    "marketing",
    "blog",
    "landing page copy",
    "copy for",
    "summarize",
    "summarise",
    "research",
    "plan my",
    "book ",
    "flight",
    "write a message",
    "announcement",
];
const QUESTION_STARTS: &[&str] = &[
    "what ",
    "what's ",
    "whats ",
    "where ",
    "which ",
    "why ",
    "how does ",
    "how do ",
    "is there ",
    "does ",
    "do we ",
    "can you explain",
    "explain ",
    "who ",
    "when ",
];
const HIGH_RISK_WORDS: &[&str] = &[
    "migration",
    "auth",
    "payment",
    "billing",
    "stripe",
    "delete",
    "drop table",
    "production",
    "deploy",
    ".env",
    "secret",
    "password",
    "permissions",
];
/// Words that mean the answer has to be looked up live: GitHub, CI, other projects, or
/// how work is going. The side chat only reads this folder, so these go to the head
/// agent, which can run `gh`, sees every project and knows what its workers are doing.
/// Matched as whole words, so "pr" isn't found in "price".
const LIVE_WORDS: &[&str] = &[
    "github",
    "repo",
    "repos",
    "repository",
    "repositories",
    "pr",
    "prs",
    "pull",
    "issue",
    "issues",
    "ci",
    "pipeline",
    "checks",
    "actions",
    "status",
    "progress",
    "recent",
    "recently",
    "latest",
    "merged",
    "landed",
    "branch",
    "branches",
    "commit",
    "commits",
    "deployed",
    "worker",
    "workers",
    "inbox",
    "watcher",
    "watchers",
    "today",
    "yesterday",
    // Meridian's own state: which projects there are, which are open. Only the head
    // agent has the directory; the side chat sees one folder.
    "projects",
    "sidebar",
];
/// The same, as phrases.
const LIVE_PHRASES: &[&str] = &[
    "pull request",
    "going on",
    "what happened",
    "night shift",
    "other project",
    "this week",
    "last week",
    "up to date",
    "on the web",
    "look up",
    "which project",
    "what project",
    "my project",
    "a project",
    "new project",
    "have open",
    "project open",
    "are open",
    "is open",
    "opened",
    "working on",
];

fn has_word(text: &str, words: &[&str]) -> bool {
    text.split(|c: char| !c.is_alphanumeric())
        .any(|token| words.contains(&token))
}

/// Whether answering needs more than this folder's files.
fn needs_live_look(text: &str) -> bool {
    has_word(text, LIVE_WORDS) || contains_any(text, LIVE_PHRASES)
}

/// Asking for work, even when phrased as a question ("can you fix…").
const WORK_VERBS: &[&str] = &[
    "fix",
    "add",
    "build",
    "make",
    "write",
    "change",
    "update",
    "remove",
    "implement",
    "create",
    "draft",
    "send",
    "refactor",
    "rename",
    "move",
];

fn contains_any(text: &str, words: &[&str]) -> bool {
    words.iter().any(|w| text.contains(w))
}

fn file_like(text: &str) -> bool {
    text.split_whitespace().any(|w| {
        let w = w.trim_matches(|c: char| !c.is_alphanumeric() && c != '.' && c != '/' && c != '_');
        let ext = w.rsplit('.').next().unwrap_or("");
        w.contains('.')
            && matches!(
                ext,
                "rs" | "ts"
                    | "tsx"
                    | "js"
                    | "jsx"
                    | "py"
                    | "go"
                    | "toml"
                    | "json"
                    | "css"
                    | "md"
                    | "sql"
                    | "yml"
                    | "yaml"
                    | "swift"
                    | "kt"
                    | "java"
                    | "rb"
                    | "sh"
            )
    })
}

fn risk_of(text: &str) -> Risk {
    if contains_any(text, HIGH_RISK_WORDS) {
        Risk::High
    } else if text.len() > 400 {
        Risk::Medium
    } else {
        Risk::Low
    }
}

/// The role for Build work, from what the message asks for and the roles there are.
fn role_for(text: &str, roles: &[RoleBrief]) -> Option<String> {
    let has = |name: &str| {
        roles
            .iter()
            .find(|r| r.name == name)
            .map(|r| r.name.clone())
    };
    if contains_any(text, &["review", "look over", "check this pr"]) {
        if let Some(r) = has("reviewer") {
            return Some(r);
        }
    }
    if contains_any(text, &["test", "e2e", "end to end", "reproduce"]) {
        if let Some(r) = has("tester") {
            return Some(r);
        }
    }
    has("builder")
}

/// What the rules can say for sure, or `None` when it's for the model to decide.
pub fn by_rules(message: &str, roles: &[RoleBrief]) -> Option<Route> {
    let text = message.trim().to_lowercase();
    if text.is_empty() {
        return None;
    }
    let first_line = text.lines().next().unwrap_or("");
    let asks_for_work = WORK_VERBS.iter().any(|v| {
        first_line.starts_with(v)
            || first_line.contains(&format!("you {v}"))
            || first_line.contains(&format!("please {v}"))
    });
    let route = |lane, role, reason: &str| Route {
        lane,
        role,
        risk: if lane == Lane::Question {
            Risk::Low
        } else {
            risk_of(&text)
        },
        reason: reason.to_string(),
        source: Source::Rules,
        millis: 0,
        usage: None,
    };

    let build = contains_any(&text, BUILD_WORDS) || file_like(&text) || text.contains("```");
    let general = contains_any(&text, GENERAL_WORDS);

    // A look-up the side chat can't make (GitHub, CI, another project, how work is
    // going) is the head agent's, unless it plainly asks for code to change.
    if needs_live_look(&text) && !(asks_for_work && build) {
        return Some(route(
            Lane::General,
            None,
            "needs GitHub, another project or live status",
        ));
    }
    let question = text.len() < 240
        && !asks_for_work
        && (text.ends_with('?') || QUESTION_STARTS.iter().any(|s| text.starts_with(s)));

    match (question, build, general) {
        (true, _, false) => Some(route(Lane::Question, None, "a short question, not a task")),
        (false, true, false) => Some(route(
            Lane::Build,
            role_for(&text, roles),
            "mentions code, files or tests",
        )),
        (false, false, true) => Some(route(Lane::General, None, "writing, research or outreach")),
        // Mixed signals, or none: the model decides.
        _ => None,
    }
}

// ---------------------------------------------------------------- the model

/// Decides what the rules couldn't. Implementations must answer quickly or not at all.
#[allow(async_fn_in_trait)]
pub trait Decider {
    async fn decide(&self, message: &str, roles: &[RoleBrief], cwd: &Path)
        -> anyhow::Result<Route>;
}

/// The newest Haiku through the `claude` CLI, on the subscription, with no tools.
pub struct Haiku;

#[derive(Deserialize)]
struct ModelAnswer {
    lane: Lane,
    #[serde(default)]
    role: Option<String>,
    risk: Risk,
    #[serde(default)]
    reason: String,
}

/// The router's instructions, as its whole system prompt. They change only when the fleet
/// does, so back-to-back decisions read them from cache.
fn instructions(roles: &[RoleBrief]) -> String {
    let roles = roles
        .iter()
        .map(|r| {
            format!(
                "- {}: {}",
                r.name,
                r.brief
                    .as_deref()
                    .unwrap_or("")
                    .lines()
                    .next()
                    .unwrap_or("")
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "You route messages in Meridian, an app where a head agent plans and delegates software work to workers.\n\
         Classify the message below. Answer with ONE line of JSON and nothing else:\n\
         {{\"lane\":\"question|general|build\",\"role\":\"<role name or null>\",\"risk\":\"low|medium|high\",\"reason\":\"<under 10 words>\"}}\n\n\
         lane: question = a quick question answerable from this folder's files or general knowledge alone, not work; general = writing, planning, email, marketing, research, web tasks, and any question that needs GitHub (repos, pull requests, issues, CI), another project, Meridian's own state (which projects exist or are open, what is waiting for review), the status or progress of work, or anything current; build = changing, testing or reviewing code.\n\
         role: for build only, the best role from this list, else null:\n{roles}\n\
         risk: high if it touches payments, auth, data deletion, migrations, secrets or production; medium for larger changes; else low.\n\n\
         The person's message comes next, between <<< and >>>."
    )
}

/// The message to classify, as the only user turn.
fn prompt(message: &str) -> String {
    format!("<<<\n{message}\n>>>")
}

/// An empty folder to run the router in: it has no tools, and in the project folder the
/// CLI would still load that project's CLAUDE.md and git status into a one-line answer.
fn router_dir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join("meridian-router");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// The first `{...}` in the model's reply, parsed.
fn parse_answer(text: &str, roles: &[RoleBrief]) -> anyhow::Result<Route> {
    let start = text
        .find('{')
        .ok_or_else(|| anyhow::anyhow!("no JSON in the router's answer"))?;
    let end = text
        .rfind('}')
        .ok_or_else(|| anyhow::anyhow!("no JSON in the router's answer"))?;
    let answer: ModelAnswer = serde_json::from_str(&text[start..=end])?;
    // Only a role that exists, and only for Build.
    let role = answer
        .role
        .filter(|r| answer.lane == Lane::Build && roles.iter().any(|known| &known.name == r));
    Ok(Route {
        lane: answer.lane,
        role,
        risk: answer.risk,
        reason: answer.reason.chars().take(80).collect(),
        source: Source::Model,
        millis: 0,
        usage: None,
    })
}

impl Decider for Haiku {
    async fn decide(
        &self,
        message: &str,
        roles: &[RoleBrief],
        _cwd: &Path,
    ) -> anyhow::Result<Route> {
        let spec = WorkerSpec {
            run_id: "router".into(),
            role_name: "router".into(),
            role: Role {
                provider: Provider::Claude,
                model: Some("haiku".into()),
                isolation: Isolation::None,
                tools: Vec::new(),
                brief: None,
                permission_mode: None,
                base_url: None,
                provider_opts: Default::default(),
                fallback_role: None,
                max_turns: Some(1),
            },
            // Long messages are cut: the start says what kind of work it is.
            task: prompt(&message.chars().take(2000).collect::<String>()),
            cwd: router_dir(),
            context_files: Vec::new(),
            extras: crate::extensions::WorkerExtras {
                system_prompt: Some(instructions(roles)),
                ephemeral: true,
                ..Default::default()
            },
            resume_session_id: None,
        };
        let (sink, _events) = tokio::sync::mpsc::unbounded_channel();
        let outcome = agents::claude::run(&spec, &sink).await?;
        if outcome.is_error {
            anyhow::bail!("the router model failed: {}", outcome.text);
        }
        let mut route = parse_answer(&outcome.text, roles)?;
        route.usage = Some((outcome.usage, outcome.cost_usd));
        Ok(route)
    }
}

/// Rules first, then the model within `deadline`. `None` when neither could say: the
/// message goes to the head agent as it always has.
pub async fn route(
    message: &str,
    roles: &[RoleBrief],
    cwd: &Path,
    decider: Option<&impl Decider>,
    deadline: Duration,
) -> Option<Route> {
    let started = std::time::Instant::now();
    let decided = match by_rules(message, roles) {
        Some(route) => Some(route),
        None => match decider {
            Some(decider) => tokio::time::timeout(deadline, decider.decide(message, roles, cwd))
                .await
                .ok()
                .and_then(Result::ok),
            None => None,
        },
    };
    decided.map(|mut route| {
        route.millis = started.elapsed().as_millis() as u64;
        route
    })
}

/// The line the head agent sees under the person's message.
pub fn hint(route: &Route) -> String {
    let lane = match route.lane {
        Lane::Question => "a quick question",
        Lane::General => "General (your own work)",
        Lane::Build => "Build (for the workers)",
    };
    let role = route
        .role
        .as_ref()
        .map(|r| format!(", suggested role {r}"))
        .unwrap_or_default();
    let risk = match route.risk {
        Risk::Low => "low",
        Risk::Medium => "medium",
        Risk::High => "high",
    };
    // Build work carries how hard its change should be checked: the risk read here, as
    // the `rigor` a delegation takes.
    let rigor = match (route.lane, route.risk) {
        (Lane::Build, Risk::High) => ", delegate with rigor thorough",
        _ => "",
    };
    format!(
        "\n\n[Meridian's router: {lane}{role}, {risk} risk ({}){rigor}. A suggestion from a quick classifier, not the person's words; use your own judgment.]",
        route.reason
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_instructions_stay_put_and_only_the_message_changes() {
        let a = instructions(&roles());
        assert!(a.contains("ONE line of JSON"));
        // Nothing of the message in the cached part.
        assert!(!a.contains("fix the login bug"));
        assert_eq!(prompt("fix the login bug"), "<<<\nfix the login bug\n>>>");
        assert_eq!(a, instructions(&roles()));
    }

    #[test]
    fn the_router_runs_outside_the_project() {
        let dir = router_dir();
        assert!(dir.is_dir());
        assert!(!dir.join(".git").exists());
    }

    fn roles() -> Vec<RoleBrief> {
        ["builder", "tester", "reviewer"]
            .into_iter()
            .map(|name| RoleBrief {
                name: name.into(),
                brief: None,
            })
            .collect()
    }

    #[test]
    fn code_work_goes_to_build_with_a_role() {
        let r = by_rules("Fix the failing test in src/billing/invoice.ts", &roles()).unwrap();
        assert_eq!(r.lane, Lane::Build);
        assert_eq!(r.role.as_deref(), Some("tester"));
        let r = by_rules("refactor the parser into its own module", &roles()).unwrap();
        assert_eq!((r.lane, r.role.as_deref()), (Lane::Build, Some("builder")));
    }

    #[test]
    fn writing_goes_to_general() {
        let r = by_rules("Draft a launch email for the beta list", &roles()).unwrap();
        assert_eq!(r.lane, Lane::General);
        assert_eq!(r.role, None);
    }

    #[test]
    fn a_short_question_is_a_question() {
        let r = by_rules("Where is the merge gate's risk decided?", &roles()).unwrap();
        assert_eq!(r.lane, Lane::Question);
    }

    /// From real use: each went to the side chat, which can't see GitHub or other projects.
    #[test]
    fn look_ups_the_side_chat_cant_make_go_to_the_head_agent() {
        for message in [
            "can you check the meridian github repo, have there been any recent pr activity",
            "whats the status on gitfor office project",
            "In the GitforOFFICE project: whats going on with this project",
            "any new issues?",
            "did the CI pass on main?",
            "what are the workers doing?",
            "which PRs merged today?",
            "Which projects do I have open?",
            "what projects are there?",
            "is the smoke test project open?",
            "what are you working on?",
        ] {
            let r = by_rules(message, &roles()).unwrap();
            assert_eq!(r.lane, Lane::General, "{message}");
        }
        // Still the side chat's: answerable from the files alone. "pr" is a word, not a
        // substring, so "price" and "problem" don't count.
        for message in [
            "what does this regex do?",
            "where is the price shown?",
            "Where is the merge gate's risk decided?",
        ] {
            assert_eq!(
                by_rules(message, &roles()).unwrap().lane,
                Lane::Question,
                "{message}"
            );
        }
        // Asking for the code to change stays Build.
        let r = by_rules("fix the failing CI tests in the parser", &roles()).unwrap();
        assert_eq!(r.lane, Lane::Build);
    }

    #[test]
    fn a_request_phrased_as_a_question_is_not_a_question() {
        let r = by_rules("can you fix the login bug?", &roles());
        assert!(!matches!(
            r,
            Some(Route {
                lane: Lane::Question,
                ..
            })
        ));
    }

    #[test]
    fn risky_work_is_high_risk() {
        let r = by_rules(
            "add a migration for the stripe subscription table",
            &roles(),
        )
        .unwrap();
        assert_eq!(r.risk, Risk::High);
    }

    #[test]
    fn mixed_or_unclear_messages_are_left_to_the_model() {
        assert!(by_rules("hmm, let's think about next week", &roles()).is_none());
        assert!(by_rules("write a blog post about the new endpoint", &roles()).is_none());
    }

    #[test]
    fn the_models_answer_is_parsed_and_checked() {
        let r = parse_answer(
            "Sure: {\"lane\":\"build\",\"role\":\"architect\",\"risk\":\"medium\",\"reason\":\"code change\"}",
            &roles(),
        )
        .unwrap();
        assert_eq!(r.lane, Lane::Build);
        // A role that isn't in the fleet is dropped, not passed on.
        assert_eq!(r.role, None);
        assert_eq!(r.source, Source::Model);
        assert!(parse_answer("no idea", &roles()).is_err());
    }

    struct Slow;
    impl Decider for Slow {
        async fn decide(&self, _: &str, _: &[RoleBrief], _: &Path) -> anyhow::Result<Route> {
            tokio::time::sleep(Duration::from_secs(5)).await;
            anyhow::bail!("never")
        }
    }

    #[tokio::test]
    async fn a_slow_model_is_given_up_on() {
        let r = route(
            "hmm, let's think",
            &roles(),
            Path::new("/tmp"),
            Some(&Slow),
            Duration::from_millis(50),
        )
        .await;
        assert!(r.is_none());
        let r = route(
            "fix the bug in main.rs",
            &roles(),
            Path::new("/tmp"),
            Some(&Slow),
            Duration::from_millis(50),
        )
        .await;
        assert_eq!(r.unwrap().source, Source::Rules);
    }

    #[test]
    fn the_hint_says_it_is_a_suggestion() {
        let r = by_rules("fix the bug in main.rs", &roles()).unwrap();
        let h = hint(&r);
        assert!(
            h.contains("Build") && h.contains("builder") && h.contains("not the person's words")
        );
        assert!(!h.contains("rigor"));
    }

    #[test]
    fn risky_build_work_is_hinted_as_thorough() {
        let r = Route {
            risk: Risk::High,
            ..by_rules("fix the bug in main.rs", &roles()).unwrap()
        };
        assert!(hint(&r).contains("rigor thorough"));
    }
}
