//! Matching the model to the task: a lighter one for easy work, a stronger one for hard.
//!
//! The decision is plain rules over the brief: instant, free, and the same every time.
//! They only move work on clear evidence, in either direction; anything in doubt stays on
//! the role's own model, which is what the person chose. The head agent, which has seen
//! the code, can settle it with a `Difficulty:` line in the task. The line lives in the
//! task text for the reason the `Done when:` list does (see [`crate::done`]): everything
//! that carries the task then carries it too, a restart and a native subagent included.
//!
//! Being wrong is cheap by design. Easy work that fails its checks, stalls or is sent
//! back goes up to the role's own model for the next pass, and a change still failing on
//! its second automatic round goes to the stronger one (see [`after_send_back`]).
//!
//! What it never does: use a lighter model on sensitive or thoroughly checked work, use a
//! stronger one when a usage window is nearly spent, or pick a model for a role that
//! isn't on one of Claude's aliases unless the role names it (`easy_model`,
//! `hard_model`). Another backend's models, and what they cost, are the person's call.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::quota::QuotaWindow;
use crate::rigor::Rigor;
use crate::roles::{Isolation, Limits, Provider, Role};
use crate::router::{has_term, normalized, HIGH_RISK_WORDS};

#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Difficulty {
    Easy,
    #[default]
    Normal,
    Hard,
}

impl Difficulty {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Easy => "easy",
            Self::Normal => "normal",
            Self::Hard => "hard",
        }
    }
}

/// How hard a task is, and in a few words why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub difficulty: Difficulty,
    pub reason: String,
}

/// The model a worker runs on, when it isn't simply its role's.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub difficulty: Difficulty,
    /// `None` is the role's own model.
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub reason: String,
}

// ---------------------------------------------------------------- the task's own line

const LINE: &str = "Difficulty:";

/// `task` with a line saying how hard it is, above its `Done when:` list if it has one.
/// A task that already says is left alone.
pub fn with_line(task: &str, difficulty: Option<Difficulty>) -> String {
    match difficulty {
        Some(difficulty) if stated(task).is_none() => {
            format!("{}\n\n{LINE} {}", task.trim_end(), difficulty.as_str())
        }
        _ => task.to_string(),
    }
}

/// What the task says about itself, on a line of its own.
pub fn stated(task: &str) -> Option<Difficulty> {
    own_text(task).lines().rev().find_map(line_level)
}

fn line_level(line: &str) -> Option<Difficulty> {
    let line: String = line
        .trim()
        .chars()
        .filter(|c| !matches!(c, '*' | '_' | '#'))
        .collect::<String>()
        .to_ascii_lowercase();
    match line
        .trim()
        .strip_prefix("difficulty:")?
        .trim()
        .trim_end_matches('.')
    {
        "easy" => Some(Difficulty::Easy),
        "normal" => Some(Difficulty::Normal),
        "hard" => Some(Difficulty::Hard),
        _ => None,
    }
}

/// The task without what earlier plan steps reported: their words are not this task's.
fn own_text(task: &str) -> &str {
    task.find(&format!("\n{}", crate::done::HANDOVER))
        .map_or(task, |at| &task[..at])
}

// ---------------------------------------------------------------- the rules

/// Work that takes thought wherever it turns up. One alone is not enough: a brief can
/// mention performance in passing.
const HARD_TERMS: &[&str] = &[
    "race condition",
    "deadlock",
    "concurrency",
    "concurrent",
    "thread-safe",
    "thread safety",
    "memory leak",
    "data loss",
    "distributed",
    "architecture",
    "redesign",
    "rewrite",
    "from scratch",
    "algorithm",
    "intermittent",
    "intermittently",
    "flaky",
    "root cause",
    "performance",
    "optimize",
    "optimise",
    "optimization",
    "optimisation",
    "bottleneck",
    "backward compatible",
    "backwards compatible",
    "backward compatibility",
    "backwards compatibility",
    "parser",
    "compiler",
    "state machine",
    "protocol",
    "encryption",
    "migration",
    "across the codebase",
    "throughout the codebase",
];

/// Small, mechanical edits.
const EASY_TERMS: &[&str] = &[
    "typo",
    "spelling",
    "wording",
    "reword",
    "rename",
    "code comment",
    "doc comment",
    "docstring",
    "readme",
    "changelog",
    "button text",
    "button label",
    "placeholder text",
    "tooltip",
    "version number",
    "bump the version",
    "unused import",
    "config value",
    "default value",
];

/// Signs that there is more to a task than the small edit it also mentions.
const NOT_EASY_TERMS: &[&str] = &[
    "bug",
    "crash",
    "regression",
    "debug",
    "investigate",
    "figure out",
    "refactor",
    "implement",
    "feature",
    "endpoint",
    "build a",
    "everywhere",
    "every file",
    "all files",
    "failing",
];

/// An easy brief is a short one.
const EASY_CHARS: usize = 600;
const EASY_FILES: usize = 2;
const EASY_POINTS: usize = 3;
/// Past these, a task has a lot in it.
const LONG_CHARS: usize = 2_500;
const MANY_FILES: usize = 6;
const MANY_POINTS: usize = 5;

/// How hard `task` is. `rigor` is the checking level asked for, when one was.
pub fn judge(task: &str, context_files: usize, rigor: Option<Rigor>) -> Call {
    let call = |difficulty, reason: String| Call { difficulty, reason };
    let own = own_text(task);
    let said = stated(task);
    let points = crate::done::points_of(own).len();

    // What the checking level told the worker is ours, not the task's.
    let mut text = own.to_string();
    for level in [Rigor::Quick, Rigor::Thorough] {
        if let Some(note) = level.worker_note() {
            text = text.replace(note, "");
        }
    }
    let text = normalized(&text);

    match said {
        Some(Difficulty::Hard) => return call(Difficulty::Hard, "the task says so".into()),
        Some(Difficulty::Normal) => return call(Difficulty::Normal, "the task says so".into()),
        _ => {}
    }

    // A mistake here is expensive however small the edit is, so no lighter model.
    let careful = rigor == Some(Rigor::Thorough) || has_term(&text, HIGH_RISK_WORDS);
    if said == Some(Difficulty::Easy) {
        return if careful {
            call(Difficulty::Normal, "small, but sensitive".into())
        } else {
            call(Difficulty::Easy, "the task says so".into())
        };
    }

    let chars = text.chars().count();
    let hard: Vec<&str> = HARD_TERMS
        .iter()
        .copied()
        .filter(|term| has_term(&text, &[term]))
        .collect();
    let mut weight = hard.len();
    weight += usize::from(rigor == Some(Rigor::Thorough));
    weight += usize::from(chars > LONG_CHARS);
    weight += usize::from(context_files >= MANY_FILES);
    weight += usize::from(points >= MANY_POINTS);
    if let (Some(first), true) = (hard.first(), weight >= 2) {
        let also = hard
            .get(1)
            .copied()
            .unwrap_or(if rigor == Some(Rigor::Thorough) {
                "needs care"
            } else {
                "a lot to do"
            });
        return call(Difficulty::Hard, format!("{first}, {also}"));
    }

    let small = chars <= EASY_CHARS && context_files <= EASY_FILES && points <= EASY_POINTS;
    if small && !careful && hard.is_empty() && !has_term(&text, NOT_EASY_TERMS) {
        if let Some(term) = EASY_TERMS.iter().find(|term| has_term(&text, &[term])) {
            return call(Difficulty::Easy, format!("a small edit ({term})"));
        }
        if rigor == Some(Rigor::Quick) {
            return call(Difficulty::Easy, "a small edit".into());
        }
    }
    call(Difficulty::Normal, String::new())
}

/// How hard to treat work that has come back for another pass: what it was run as wasn't
/// enough. `failed_rounds` counts the automatic fix rounds so far, this one included;
/// 0 when someone else sent it back.
pub fn after_send_back(before: Difficulty, failed_rounds: u32) -> Call {
    let (difficulty, reason) = match before {
        Difficulty::Easy => (Difficulty::Normal, "the lighter model's work came back"),
        Difficulty::Normal if failed_rounds >= 2 => {
            (Difficulty::Hard, "still failing after a fix round")
        }
        same => (same, "as before"),
    };
    Call {
        difficulty,
        reason: reason.into(),
    }
}

// ---------------------------------------------------------------- the model

/// Claude's aliases, lightest first. Aliases only: a full model id is a version somebody
/// pinned, and `fable` a choice nothing here second-guesses.
const LADDER: &[&str] = &["haiku", "sonnet", "opus"];

fn step(role: &Role, by: isize) -> Option<&'static str> {
    // Reading roles are left alone: a reviewer's or an architect's model is its point.
    if role.provider != Provider::Claude
        || !matches!(role.isolation, Isolation::Worktree | Isolation::Shared)
    {
        return None;
    }
    let at = LADDER
        .iter()
        .position(|m| Some(*m) == role.model.as_deref())?;
    LADDER.get(at.checked_add_signed(by)?).copied()
}

/// Whether every known usage window still has room for a stronger model. An unknown
/// figure doesn't count against it.
fn has_room(windows: &[QuotaWindow], line: u8, now: i64) -> bool {
    line == 0
        || !windows
            .iter()
            .any(|w| w.used_percent >= f64::from(line) && !w.resets_at.is_some_and(|at| at <= now))
}

/// The model for a task this hard on this role. `windows` are the role's provider's, when
/// known.
pub fn choose(
    role: &Role,
    call: &Call,
    limits: &Limits,
    windows: &[QuotaWindow],
    now: i64,
) -> Choice {
    let own = |reason: &str| Choice {
        difficulty: call.difficulty,
        model: None,
        reason: reason.to_string(),
    };
    if !limits.match_difficulty {
        return own("");
    }
    let model = match call.difficulty {
        Difficulty::Normal => None,
        Difficulty::Easy => role
            .easy_model
            .clone()
            .or_else(|| step(role, -1).map(str::to_string)),
        Difficulty::Hard => role
            .hard_model
            .clone()
            .or_else(|| step(role, 1).map(str::to_string)),
    };
    let Some(model) = model.filter(|m| Some(m) != role.model.as_ref()) else {
        return own(&call.reason);
    };
    if call.difficulty == Difficulty::Hard
        && !has_room(windows, limits.shift_at_window_percent, now)
    {
        return own("hard, but a usage window is nearly spent");
    }
    Choice {
        difficulty: call.difficulty,
        model: Some(model),
        reason: call.reason.clone(),
    }
}

// ---------------------------------------------------------------- native subagents
//
// A native subagent is started by Claude Code, not by the engine, so its model is set by
// the `PreToolUse` hook: a separate, short-lived process. The two talk through small files
// under `.harness/`: the engine leaves Claude's latest usage windows for the hook, and the
// hook leaves what it chose for the engine to pick up when the subagent starts.

const WINDOWS_FILE: &str = ".harness/claude-windows.json";
const CHOICES_DIR: &str = ".harness/models";
/// A choice nobody picked up (the call was refused, say) is dropped after this long.
const CHOICE_TTL: std::time::Duration = std::time::Duration::from_secs(60 * 60);

fn write_json(path: &Path, value: &impl Serialize) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec(value)?)?;
    std::fs::rename(&tmp, path)
}

pub fn save_windows(project: &Path, windows: &[QuotaWindow]) {
    if let Err(err) = write_json(&project.join(WINDOWS_FILE), &windows) {
        tracing::debug!("could not note Claude's usage windows: {err}");
    }
}

pub fn load_windows(project: &Path) -> Vec<QuotaWindow> {
    std::fs::read(project.join(WINDOWS_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Where the choice for one tool call goes. `None` for an id that isn't a plain name.
fn choice_file(project: &Path, tool_use_id: &str) -> Option<PathBuf> {
    let plain = !tool_use_id.is_empty()
        && tool_use_id.len() <= 100
        && tool_use_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
    plain.then(|| {
        project
            .join(CHOICES_DIR)
            .join(format!("{tool_use_id}.json"))
    })
}

/// Leave a choice for the engine. False when it couldn't be left.
pub fn leave_choice(project: &Path, tool_use_id: &str, choice: &Choice) -> bool {
    let Some(file) = choice_file(project, tool_use_id) else {
        return false;
    };
    if let Ok(old) = std::fs::read_dir(project.join(CHOICES_DIR)) {
        for entry in old.flatten() {
            let stale = entry
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > CHOICE_TTL));
            if stale {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    write_json(&file, choice).is_ok()
}

/// Pick up the choice left for a tool call, once.
pub fn take_choice(project: &Path, tool_use_id: &str) -> Option<Choice> {
    let file = choice_file(project, tool_use_id)?;
    let choice = serde_json::from_slice(&std::fs::read(&file).ok()?).ok();
    let _ = std::fs::remove_file(&file);
    choice
}

/// Whether the `Agent` tool's `model` parameter takes this: aliases only, never a full id.
pub fn is_alias(model: &str) -> bool {
    LADDER.contains(&model) || model == "fable"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roles::RoleRegistry;

    fn level(task: &str) -> Difficulty {
        judge(task, 0, None).difficulty
    }

    #[test]
    fn only_clear_evidence_moves_a_task_off_its_roles_model() {
        for easy in [
            "Fix the typo in the settings heading.",
            "Rename `getUser` to `fetchUser` in src/user.ts.",
            "Update the README install section to say Node 22.",
            "Change the button label from Save to Apply in Editor.tsx",
        ] {
            assert_eq!(level(easy), Difficulty::Easy, "{easy}");
        }
        for normal in [
            "Add a CSV export button to the reports page.",
            "Fix the bug where the typo checker crashes on empty input.",
            "Implement a comments feature on posts.",
            "Rename the user model everywhere.",
            "Fix the slow performance of the list.",
            "Add a label printing endpoint and mention it in the readme.",
            "",
        ] {
            assert_eq!(level(normal), Difficulty::Normal, "{normal}");
        }
        for hard in [
            "Find the root cause of the intermittent failure in the sync worker.",
            "Rewrite the query parser so nested filters work.",
            "There is a race condition between save and close that causes data loss.",
        ] {
            assert_eq!(level(hard), Difficulty::Hard, "{hard}");
        }
    }

    #[test]
    fn a_lot_to_do_makes_one_hard_sign_count() {
        let task = "Improve performance of the importer.";
        assert_eq!(judge(task, 1, None).difficulty, Difficulty::Normal);
        assert_eq!(judge(task, MANY_FILES, None).difficulty, Difficulty::Hard);
        let points: Vec<String> = (0..MANY_POINTS).map(|i| format!("point {i}")).collect();
        let listed = crate::done::with_points(task, &points);
        assert_eq!(judge(&listed, 1, None).difficulty, Difficulty::Hard);
        // Length alone says nothing about difficulty.
        let long = "Add these rows to the table. ".repeat(200);
        assert_eq!(judge(&long, 1, None).difficulty, Difficulty::Normal);
    }

    #[test]
    fn care_keeps_work_off_the_lighter_model() {
        assert_eq!(
            level("Fix the typo in the password reset email."),
            Difficulty::Normal
        );
        assert_eq!(
            judge("Fix the typo in the heading.", 0, Some(Rigor::Thorough)).difficulty,
            Difficulty::Normal
        );
        // Even when the head agent calls it easy.
        assert_eq!(
            level("Tweak the auth timeout.\n\nDifficulty: easy"),
            Difficulty::Normal
        );
    }

    #[test]
    fn the_checking_level_counts_but_its_note_to_the_worker_does_not() {
        let task = "Make the sidebar 20px wider.";
        assert_eq!(judge(task, 0, None).difficulty, Difficulty::Normal);
        for rigor in [Rigor::Quick, Rigor::Thorough] {
            let noted = format!("{task}\n\n{}", rigor.worker_note().unwrap());
            assert_eq!(judge(&noted, 0, None).difficulty, Difficulty::Normal);
            assert_eq!(
                judge(&noted, 0, Some(rigor)),
                judge(task, 0, Some(rigor)),
                "{rigor:?}"
            );
        }
        assert_eq!(
            judge(task, 0, Some(Rigor::Quick)).difficulty,
            Difficulty::Easy
        );
    }

    #[test]
    fn the_line_in_the_task_settles_it() {
        let task = with_line("Fix the typo.", Some(Difficulty::Hard));
        assert_eq!(task, "Fix the typo.\n\nDifficulty: hard");
        assert_eq!(level(&task), Difficulty::Hard);
        // Said once, and beside a "done" list both still read.
        assert_eq!(with_line(&task, Some(Difficulty::Easy)), task);
        let both = crate::done::with_points(&task, &["the heading reads Settings".into()]);
        assert_eq!(stated(&both), Some(Difficulty::Hard));
        assert_eq!(crate::done::points_of(&both).len(), 1);
        assert_eq!(stated("**Difficulty:** Easy."), Some(Difficulty::Easy));
        assert_eq!(stated("Difficulty: hard to say"), None);
    }

    #[test]
    fn an_earlier_steps_report_does_not_decide_this_one() {
        let task = format!(
            "Update the README.\n\n{}:\n\nFixed a race condition with data loss.\n\nDifficulty: hard",
            crate::done::HANDOVER
        );
        assert_eq!(level(&task), Difficulty::Easy);
    }

    fn fleet() -> RoleRegistry {
        RoleRegistry::from_toml(
            r#"
[roles.builder]
provider = "claude"
model = "sonnet"
isolation = "worktree"
[roles.strong]
provider = "claude"
model = "opus"
isolation = "worktree"
[roles.pinned]
provider = "claude"
model = "claude-sonnet-5-6"
isolation = "worktree"
[roles.architect]
provider = "claude"
model = "opus"
isolation = "readonly"
[roles.codex]
provider = "codex"
isolation = "worktree"
[roles.named]
provider = "codex"
model = "mid"
isolation = "worktree"
easy_model = "small"
hard_model = "big"
"#,
        )
        .unwrap()
    }

    fn pick(role: &str, difficulty: Difficulty, limits: &Limits, used: f64) -> Option<String> {
        let window = QuotaWindow {
            label: "weekly".into(),
            used_percent: used,
            resets_at: Some(1_000),
        };
        let call = Call {
            difficulty,
            reason: "why".into(),
        };
        choose(&fleet().roles[role], &call, limits, &[window], 500).model
    }

    #[test]
    fn claude_builders_move_one_step_and_everyone_else_only_where_told() {
        use Difficulty::*;
        let limits = Limits::default();
        let pick = |role, d| pick(role, d, &limits, 10.0);
        assert_eq!(pick("builder", Easy).as_deref(), Some("haiku"));
        assert_eq!(pick("builder", Normal), None);
        assert_eq!(pick("builder", Hard).as_deref(), Some("opus"));
        assert_eq!(pick("strong", Easy).as_deref(), Some("sonnet"));
        assert_eq!(pick("strong", Hard), None);
        for untouched in ["pinned", "architect", "codex"] {
            assert_eq!(pick(untouched, Easy), None, "{untouched}");
            assert_eq!(pick(untouched, Hard), None, "{untouched}");
        }
        assert_eq!(pick("named", Easy).as_deref(), Some("small"));
        assert_eq!(pick("named", Hard).as_deref(), Some("big"));
    }

    #[test]
    fn a_spent_window_stops_the_step_up_but_not_the_step_down() {
        use Difficulty::*;
        let limits = Limits::default();
        assert_eq!(pick("builder", Hard, &limits, 85.0), None);
        assert_eq!(
            pick("builder", Easy, &limits, 85.0).as_deref(),
            Some("haiku")
        );
        let off = Limits {
            match_difficulty: false,
            ..Limits::default()
        };
        assert_eq!(pick("builder", Easy, &off, 10.0), None);
        assert_eq!(pick("builder", Hard, &off, 10.0), None);
        // A window that has since reset doesn't count.
        let call = Call {
            difficulty: Hard,
            reason: String::new(),
        };
        let old = QuotaWindow {
            label: "5h".into(),
            used_percent: 95.0,
            resets_at: Some(100),
        };
        let choice = choose(&fleet().roles["builder"], &call, &limits, &[old], 500);
        assert_eq!(choice.model.as_deref(), Some("opus"));
    }

    #[test]
    fn work_that_comes_back_goes_up() {
        use Difficulty::*;
        assert_eq!(after_send_back(Easy, 1).difficulty, Normal);
        assert_eq!(after_send_back(Easy, 0).difficulty, Normal);
        assert_eq!(after_send_back(Normal, 0).difficulty, Normal);
        assert_eq!(after_send_back(Normal, 1).difficulty, Normal);
        assert_eq!(after_send_back(Normal, 2).difficulty, Hard);
        assert_eq!(after_send_back(Hard, 2).difficulty, Hard);
    }

    #[test]
    fn a_choice_is_picked_up_once_and_only_under_a_plain_name() {
        let dir = tempfile::tempdir().unwrap();
        let choice = Choice {
            difficulty: Difficulty::Easy,
            model: Some("haiku".into()),
            reason: "a small edit".into(),
        };
        assert!(leave_choice(dir.path(), "toolu_1", &choice));
        assert_eq!(take_choice(dir.path(), "toolu_1"), Some(choice.clone()));
        assert_eq!(take_choice(dir.path(), "toolu_1"), None);
        assert!(!leave_choice(dir.path(), "../evil", &choice));
        assert!(!leave_choice(dir.path(), "", &choice));
    }
}
