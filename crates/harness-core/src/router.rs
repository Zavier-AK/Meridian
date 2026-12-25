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

/// Matched by `has_term`: whole words, or the word with a common ending ("fixes",
/// "deployed", "migrations"), never inside another word ("prefix", "author", "preflight").
const BUILD_WORDS: &[&str] = &[
    "fix",
    "bug",
    "debug",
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
    "book",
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
pub(crate) const HIGH_RISK_WORDS: &[&str] = &[
    "migration",
    "auth",
    "oauth",
    "authentication",
    "authenticate",
    "authorization",
    "authorisation",
    "authorize",
    "authorise",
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
    // How the build is doing on CI, not something the side chat can run or see.
    "build green",
    "build red",
    "build broken",
    "build passing",
    "build failing",
    "build pass",
    "tests pass",
    "tests passed",
    "tests passing",
    "tests failing",
    "is it green",
    // How things are going, in so many words.
    "how's it going",
    "hows it going",
    "how is it going",
    "how it's going",
    "how are things",
    "any news",
    "any update",
    "what's new",
    "whats new",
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

/// Endings a listed word may take and still be that word: "fixes", "deployed",
/// "migrations", "compiler", "deployment". Anything else after it makes it a different
/// word ("author" is not "auth", "fixture" is not "fix").
const ENDINGS: &[&str] = &[
    "s", "es", "d", "ed", "ing", "r", "er", "ers", "ment", "ments",
];

/// Any of `terms` in `text`, each starting at a word boundary and ending at one, or
/// with one of the `ENDINGS`.
pub(crate) fn has_term(text: &str, terms: &[&str]) -> bool {
    terms.iter().any(|term| {
        text.match_indices(term).any(|(at, _)| {
            let starts_word = !term.starts_with(char::is_alphanumeric)
                || !text[..at]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_alphanumeric);
            if !starts_word {
                return false;
            }
            if !term.ends_with(char::is_alphanumeric) {
                return true;
            }
            let rest = &text[at + term.len()..];
            let tail_len = rest
                .find(|c: char| !c.is_alphanumeric())
                .unwrap_or(rest.len());
            let tail = &rest[..tail_len];
            tail.is_empty() || ENDINGS.contains(&tail)
        })
    })
}

/// `phrase` in `text` as whole words: "add" is in "please add a test", not in "address".
fn contains_phrase(text: &str, phrase: &str) -> bool {
    text.match_indices(phrase).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + phrase.len()..].chars().next();
        !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
    })
}

/// `text` begins with the word `word`: "fix the bug", not "fixture".
fn starts_with_word(text: &str, word: &str) -> bool {
    text.strip_prefix(word)
        .is_some_and(|rest| !rest.chars().next().is_some_and(char::is_alphanumeric))
}

/// Lower-cased, with typographic apostrophes and odd spaces made plain, so "What’s"
/// typed on a phone reads the same as "what's".
pub(crate) fn normalized(message: &str) -> String {
    message
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| match c {
            '\u{2018}' | '\u{2019}' | '\u{02bc}' | '\u{ff07}' => '\'',
            c if c.is_whitespace() && c != '\n' => ' ',
            c => c,
        })
        .collect()
}

/// Ends with a question mark, past any closing `!`, `.`, `)` or quote: "really?!".
fn ends_as_question(text: &str) -> bool {
    let end = text
        .trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '!' | '.' | ')' | '"' | '\''));
    end.ends_with('?') || end.ends_with('\u{ff1f}')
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
    if has_term(text, HIGH_RISK_WORDS) {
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
    if has_term(text, &["review", "look over", "check this pr"]) {
        if let Some(r) = has("reviewer") {
            return Some(r);
        }
    }
    if has_term(text, &["test", "e2e", "end to end", "reproduce"]) {
        if let Some(r) = has("tester") {
            return Some(r);
        }
    }
    has("builder")
}

/// What the rules can say for sure, or `None` when it's for the model to decide.
pub fn by_rules(message: &str, roles: &[RoleBrief]) -> Option<Route> {
    let text = normalized(message);
    if text.is_empty() {
        return None;
    }
    let first_line = text.lines().next().unwrap_or("");
    let asks_for_work = WORK_VERBS.iter().any(|v| {
        starts_with_word(first_line, v)
            || contains_phrase(first_line, &format!("you {v}"))
            || contains_phrase(first_line, &format!("please {v}"))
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

    let build = has_term(&text, BUILD_WORDS) || file_like(&text) || text.contains("```");
    let general = has_term(&text, GENERAL_WORDS);

    // A look-up the side chat can't make (GitHub, CI, another project, how work is
    // going) is the head agent's, unless it plainly asks for code to change.
    if needs_live_look(&text) && !(asks_for_work && build) {
        return Some(route(
            Lane::General,
            None,
            "needs GitHub, another project or live status",
        ));
    }
    let question = text.chars().count() < 240
        && !asks_for_work
        && (ends_as_question(&text) || QUESTION_STARTS.iter().any(|s| text.starts_with(s)));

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

/// The first complete answer object in the model's reply, parsed. Prose around it, or a
/// second object after it, doesn't matter.
fn parse_answer(text: &str, roles: &[RoleBrief]) -> anyhow::Result<Route> {
    let mut first_error = None;
    let answer = text
        .match_indices('{')
        .find_map(|(at, _)| {
            match serde_json::Deserializer::from_str(&text[at..])
                .into_iter::<ModelAnswer>()
                .next()?
            {
                Ok(answer) => Some(answer),
                Err(error) => {
                    first_error.get_or_insert(error);
                    None
                }
            }
        })
        .ok_or_else(|| match first_error {
            Some(error) => anyhow::anyhow!("the router's answer isn't valid: {error}"),
            None => anyhow::anyhow!("no JSON in the router's answer"),
        })?;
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
                easy_model: None,
                hard_model: None,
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
        assert!(parse_answer("{not json}", &roles()).is_err());
    }

    #[test]
    fn the_first_complete_answer_is_taken_when_the_model_says_more() {
        let two = "{\"lane\":\"question\",\"role\":null,\"risk\":\"low\",\"reason\":\"a\"}\n\
                   {\"lane\":\"build\",\"role\":\"builder\",\"risk\":\"high\",\"reason\":\"b\"}";
        let r = parse_answer(two, &roles()).unwrap();
        assert_eq!((r.lane, r.risk), (Lane::Question, Risk::Low));
        // Braces in the prose before it are passed over.
        let r = parse_answer(
            "Using {lane} format: {\"lane\":\"general\",\"risk\":\"medium\"} done }",
            &roles(),
        )
        .unwrap();
        assert_eq!((r.lane, r.risk), (Lane::General, Risk::Medium));
    }

    #[test]
    fn listed_words_match_whole_words_and_their_endings_only() {
        // Inside another word: not the word.
        assert!(!has_term(
            "who is the author of this module",
            HIGH_RISK_WORDS
        ));
        assert!(!has_term("add a prefix to the log lines", BUILD_WORDS));
        assert!(!has_term("the preflight request", GENERAL_WORDS));
        assert!(!has_term("what is the latest version", &["test"]));
        assert!(!has_term("open the preview", &["review"]));
        assert!(!has_term("new species emerge", BUILD_WORDS));
        // The word, or the word with a common ending: still the word.
        assert!(has_term("fixes the parser", BUILD_WORDS));
        assert!(has_term("it crashed again", BUILD_WORDS));
        assert!(has_term("two migrations", HIGH_RISK_WORDS));
        assert!(has_term("the deployment script", HIGH_RISK_WORDS));
        assert!(has_term("oauth callback", HIGH_RISK_WORDS));
        assert!(has_term("the authentication flow", HIGH_RISK_WORDS));
        assert!(has_term("update the .env file", HIGH_RISK_WORDS));
        assert!(has_term("book flights to Lisbon", GENERAL_WORDS));
        assert!(has_term("debug the parser", BUILD_WORDS));
    }

    #[test]
    fn a_word_inside_another_word_does_not_change_the_route() {
        // "author" is not "auth": an ordinary change, not high risk.
        let r = by_rules("refactor the author list component", &roles()).unwrap();
        assert_eq!((r.lane, r.risk), (Lane::Build, Risk::Low));
        // "preflight" is not "flight": code work, not travel.
        let r = by_rules("refactor the preflight check", &roles()).unwrap();
        assert_eq!(r.lane, Lane::Build);
        // "latest" is not a test: the builder, not the tester.
        let r = by_rules("refactor the latest parser", &roles()).unwrap();
        assert_eq!(r.role.as_deref(), Some("builder"));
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

    /// Many realistic messages, each with where it must (or must not) go. The side chat
    /// only reads the folder; anything live is the head agent's.
    #[test]
    fn a_table_of_real_messages_goes_where_it_should() {
        use Lane::*;
        // (message, the lane the rules must give; None = left to the model)
        let table: &[(&str, Option<Lane>)] = &[
            // GitHub, CI, status: the head agent.
            ("any updates on the PR?", Some(General)),
            ("Any update on the pull request?", Some(General)),
            ("is the build green?", Some(General)),
            ("did the tests pass on main?", Some(General)),
            ("are the tests passing?", Some(General)),
            ("what changed since yesterday?", Some(General)),
            ("what did the workers do overnight?", Some(General)),
            ("how's it going?", Some(General)),
            ("How’s it going?", Some(General)),
            ("how is the night shift going?", Some(General)),
            ("summarise my open PRs", Some(General)),
            ("show me the open issues", Some(General)),
            ("list my repos", Some(General)),
            ("check github for new issues", Some(General)),
            ("Check the CI", Some(General)),
            ("CHECK THE CI!!!", Some(General)),
            ("what's the latest release?", Some(General)),
            ("what's the status of my repos?", Some(General)),
            ("status?", Some(General)),
            ("Status", Some(General)),
            ("whats up with the CI", Some(General)),
            ("can you check on the PRs", Some(General)),
            ("have any PRs landed?", Some(General)),
            ("PR #12 — merged?", Some(General)),
            ("what's in PR#42?", Some(General)),
            ("Changelog: what's new?", Some(General)),
            ("any news?", Some(General)),
            ("ci/cd broken again?", Some(General)),
            // Small questions the files or general knowledge answer: the side chat.
            ("what's this regex do", Some(Question)),
            ("What’s this regex do", Some(Question)),
            ("WHAT DOES THIS FUNCTION DO?", Some(Question)),
            ("where is the prefix computed?", Some(Question)),
            ("what is a closure in rust?", Some(Question)),
            ("explain the difference between Rc and Arc", Some(Question)),
            ("who wrote this module?", Some(Question)),
            ("what does main.rs do?", Some(Question)),
            ("Where is the merge gate's risk decided?!", Some(Question)),
            ("is that right?!", Some(Question)),
            ("where is auth handled", Some(Question)),
            ("is there a test for the router?", Some(Question)),
            ("does the router have tests?", Some(Question)),
            ("Additionally, what does the parser do?", Some(Question)),
            ("Sender field: where is it set?", Some(Question)),
            ("Builder pattern: why is it used here?", Some(Question)),
            ("¿qué hace esta función?", Some(Question)),
            ("这个函数做什么？", Some(Question)),
            ("what\u{a0}does this do", Some(Question)),
            ("   what does this do?   ", Some(Question)),
            // Work, however it is phrased: never the side chat.
            ("can you fix the login bug?", Some(Build)),
            ("please add a test for the parser?", Some(Build)),
            ("Fix the flaky test in src/a.rs", Some(Build)),
            ("rename the prefix helper in the author module", None),
            ("debug the crashes in the uploader", Some(Build)),
            ("book flights for the offsite", Some(General)),
            // Nothing to go on: no route, and nothing panics.
            ("", None),
            ("   ", None),
            ("\n\n", None),
        ];
        let mut wrong = Vec::new();
        for (message, want) in table {
            let got = by_rules(message, &roles()).map(|r| r.lane);
            if got != *want {
                wrong.push(format!("{message:?}: want {want:?}, got {got:?}"));
            }
        }
        assert!(wrong.is_empty(), "misrouted:\n{}", wrong.join("\n"));
    }

    /// Asking for work starts with the verb itself, not a word that begins like one.
    #[test]
    fn work_verbs_are_whole_words() {
        assert!(starts_with_word("fix the bug", "fix"));
        assert!(starts_with_word("fix", "fix"));
        assert!(!starts_with_word("fixture files", "fix"));
        assert!(contains_phrase("could you add a test", "you add"));
        assert!(!contains_phrase("did you address it", "you add"));
        assert!(!contains_phrase("bayou add", "you add"));
    }

    /// Nothing about the message's size or content makes the rules panic or stall, and a
    /// very long message is never taken for a quick question.
    #[test]
    fn odd_and_huge_messages_are_handled() {
        let long = "what does this do? ".repeat(5000);
        let r = by_rules(&long, &roles());
        assert!(!matches!(
            r,
            Some(Route {
                lane: Lane::Question,
                ..
            })
        ));
        // Just under and over the limit, counted in characters, not bytes: 200 CJK
        // characters are 600 bytes but still a short question.
        let cjk = format!("{}？", "字".repeat(200));
        assert_eq!(
            by_rules(&cjk, &roles()).map(|r| r.lane),
            Some(Lane::Question)
        );
        for odd in [
            "\u{0}",
            "🙂🙂🙂",
            "?",
            "?!?!",
            "```",
            "a.rs",
            "\u{202e}what?",
        ] {
            let _ = by_rules(odd, &roles());
        }
        // The model's prompt is cut by characters, so a multi-byte message doesn't split.
        let _ = prompt(&"é".repeat(3000).chars().take(2000).collect::<String>());
    }
}
