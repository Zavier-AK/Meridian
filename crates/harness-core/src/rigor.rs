//! How hard a change is checked: quick, standard or thorough.
//!
//! One checking regime for every change spends too much on a README fix and too little on
//! a migration. The head agent can say how much care a task needs when it delegates it;
//! when it doesn't (a native subagent, say), the change decides by itself, from the same
//! deterministic signals the merge card shows. Either way a change that touches sensitive
//! paths or is very large is never checked as "quick": the floor comes from what the
//! change *is*, not from what anyone said about it.
//!
//! What each level changes, in `[verify]` terms:
//!
//! * **Quick**: the reviewer is skipped when the project's commands will run anyway (with
//!   no commands it still runs, so the change is not left unchecked), and failures go
//!   back to the worker at most once.
//! * **Standard**: `[verify]` as written.
//! * **Thorough**: the second reviewer (`escalate_to`) always looks, a reviewer's medium
//!   worries are sent back for fixing as well as serious ones, and the worker gets at
//!   least 3 fix rounds. A worker told up front is asked to test and self-review harder.

use serde::{Deserialize, Serialize};

use crate::event::DiffStat;
use crate::verify::{Risk, Signal};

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
pub enum Rigor {
    Quick,
    #[default]
    Standard,
    Thorough,
}

impl Rigor {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Quick => "quick",
            Self::Standard => "standard",
            Self::Thorough => "thorough",
        }
    }

    /// Fix rounds at this level, given the project's own setting.
    pub fn fix_rounds(self, configured: u32) -> u32 {
        match self {
            Self::Quick => configured.min(1),
            Self::Standard => configured,
            Self::Thorough if configured == 0 => 0, // the person turned them off
            Self::Thorough => configured.clamp(3, crate::roles::MAX_FIX_ROUNDS),
        }
    }

    /// What a worker is told up front, for a level someone asked for.
    pub fn worker_note(self) -> Option<&'static str> {
        match self {
            Self::Quick => Some(
                "This is a small task: make the change directly, keep it minimal, and don't \
                 refactor around it.",
            ),
            Self::Standard => None,
            Self::Thorough => Some(
                "This change needs particular care. Before you finish: cover what you \
                 changed with tests (including the edge cases), run the project's checks, \
                 then read your own diff as a strict reviewer would and fix what you find. \
                 Say in your summary what you tested and what you are unsure of.",
            ),
        }
    }
}

const PROSE_EXTENSIONS: &[&str] = &["md", "mdx", "txt", "rst", "adoc"];

fn is_prose(path: &str) -> bool {
    path.rsplit_once('.')
        .is_some_and(|(_, ext)| PROSE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

/// The level a change gets: what was asked for, raised to what the change itself calls
/// for. Returns the level and, in a few words, why.
pub fn decide(requested: Option<Rigor>, diff: &DiffStat, signals: &[Signal]) -> (Rigor, String) {
    if let Some(high) = signals.iter().find(|s| s.risk == Risk::High) {
        let why = match requested {
            Some(Rigor::Thorough) => "asked for".to_string(),
            Some(_) => format!("raised: {}", high.reason),
            None => high.reason.clone(),
        };
        return (Rigor::Thorough, why);
    }
    if let Some(requested) = requested {
        return (requested, "asked for".into());
    }
    let lines = diff.insertions + diff.deletions;
    if !diff.files.is_empty() && diff.files.iter().all(|p| is_prose(p)) && lines <= 250 {
        return (Rigor::Quick, "prose only".into());
    }
    (Rigor::Standard, "the default".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diff(files: &[&str], lines: usize) -> DiffStat {
        DiffStat {
            files_changed: files.len(),
            insertions: lines,
            deletions: 0,
            files: files.iter().map(|f| f.to_string()).collect(),
        }
    }

    fn signals(d: &DiffStat) -> Vec<Signal> {
        crate::verify::signals(d, "")
    }

    #[test]
    fn prose_is_quick_code_is_standard_sensitive_is_thorough() {
        let docs = diff(&["README.md", "docs/GUIDE.md"], 20);
        assert_eq!(decide(None, &docs, &signals(&docs)).0, Rigor::Quick);
        let code = diff(&["src/lib.rs"], 20);
        assert_eq!(decide(None, &code, &signals(&code)).0, Rigor::Standard);
        let auth = diff(&["src/auth/session.rs"], 20);
        let (rigor, why) = decide(None, &auth, &signals(&auth));
        assert_eq!(rigor, Rigor::Thorough);
        assert!(why.contains("sensitive"), "{why}");
    }

    #[test]
    fn what_was_asked_for_wins_but_never_below_what_the_change_calls_for() {
        let docs = diff(&["README.md"], 5);
        assert_eq!(
            decide(Some(Rigor::Thorough), &docs, &signals(&docs)).0,
            Rigor::Thorough
        );
        let code = diff(&["src/lib.rs"], 5);
        assert_eq!(
            decide(Some(Rigor::Quick), &code, &signals(&code)).0,
            Rigor::Quick
        );
        let migration = diff(&["db/migrations/1.sql"], 5);
        let (rigor, why) = decide(Some(Rigor::Quick), &migration, &signals(&migration));
        assert_eq!(rigor, Rigor::Thorough);
        assert!(why.starts_with("raised"), "{why}");
    }

    #[test]
    fn fix_rounds_follow_the_level_and_off_stays_off() {
        assert_eq!(Rigor::Quick.fix_rounds(2), 1);
        assert_eq!(Rigor::Standard.fix_rounds(2), 2);
        assert_eq!(Rigor::Thorough.fix_rounds(2), 3);
        assert_eq!(Rigor::Thorough.fix_rounds(5), 5);
        assert_eq!(Rigor::Thorough.fix_rounds(0), 0);
        assert_eq!(Rigor::Quick.fix_rounds(0), 0);
    }
}
