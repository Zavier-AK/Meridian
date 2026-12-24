//! How much runs without the person: the autonomy slider.
//!
//! Four stops, from most to least supervised. The engine enforces them — a delegation
//! under `Ask` does not start until someone approves it, and a merge lands on its own
//! only when the person chose a level that allows it *and* the change was verified. Nothing
//! here asks the model to behave; it is what the harness will and will not do.
//!
//! Stored per project in `.harness/autonomy.json`, which is git-excluded: the setting is
//! the person's, not the repository's. The worktree hook process reads the same file, so
//! a change applies to native subagents mid-session without restarting anything.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::done::DoneStatus;
use crate::verify::{CheckStatus, Risk, VerificationReport};

const FILE: &str = ".harness/autonomy.json";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Autonomy {
    /// Every delegation waits for the person's approval; every merge too.
    Ask,
    /// Delegation runs freely; every merge waits. How the harness always behaved.
    #[default]
    Review,
    /// Verified, low-risk changes land by themselves; the rest wait.
    LandSafe,
    /// Verified changes land by themselves unless they are high risk.
    LandMost,
}

impl Autonomy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Review => "review",
            Self::LandSafe => "land_safe",
            Self::LandMost => "land_most",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "ask" => Some(Self::Ask),
            "review" => Some(Self::Review),
            "land_safe" => Some(Self::LandSafe),
            "land_most" => Some(Self::LandMost),
            _ => None,
        }
    }

    /// One line, for the head agent and the dial's tooltip.
    pub fn summary(self) -> &'static str {
        match self {
            Self::Ask => "every delegation waits for the person's approval, and every merge",
            Self::Review => "delegations run freely; every merge waits for the person",
            Self::LandSafe => {
                "delegations run freely; verified low-risk changes land by themselves, the rest wait"
            }
            Self::LandMost => {
                "delegations run freely; verified changes land by themselves unless high risk"
            }
        }
    }

    pub fn delegation_needs_approval(self) -> bool {
        self == Self::Ask
    }

    /// Whether a checked change may land without anyone clicking.
    ///
    /// Never for a change nothing verified, never with a failed or broken check, whatever
    /// the level — auto-landing is trusting the checks, so it needs checks to trust. Nor
    /// for one whose reviewer found an agreed "done" point not met, or could not tell.
    pub fn lands(self, report: &VerificationReport) -> bool {
        let ceiling = match self {
            Self::Ask | Self::Review => return false,
            Self::LandSafe => Risk::Low,
            Self::LandMost => Risk::Medium,
        };
        report.verified
            && report.risk <= ceiling
            && !report
                .checks
                .iter()
                .any(|check| matches!(check.status, CheckStatus::Failed | CheckStatus::Error))
            && !report
                .done
                .iter()
                .any(|d| matches!(d.status, DoneStatus::Unmet | DoneStatus::Unsure))
    }
}

fn path(project: &Path) -> PathBuf {
    project.join(FILE)
}

#[derive(Serialize, Deserialize)]
struct Stored {
    level: Autonomy,
}

/// The project's level. A missing file means `Review`, today's behaviour. A file that is
/// there but cannot be read or parsed means `Ask`: the person may have chosen `Ask`, and a
/// broken file must never grant more autonomy than they asked for.
pub fn load(project: &Path) -> Autonomy {
    let file = path(project);
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Autonomy::default(),
        Err(error) => {
            tracing::warn!(
                "could not read {}: {error}; treating autonomy as ask",
                file.display()
            );
            return Autonomy::Ask;
        }
    };
    match serde_json::from_str::<Stored>(&text) {
        Ok(stored) => stored.level,
        Err(error) => {
            tracing::warn!(
                "could not parse {}: {error}; treating autonomy as ask",
                file.display()
            );
            Autonomy::Ask
        }
    }
}

pub fn save(project: &Path, level: Autonomy) -> std::io::Result<()> {
    let target = path(project);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = target.with_extension(format!("json.{}.tmp", std::process::id()));
    std::fs::write(
        &tmp,
        serde_json::to_string(&Stored { level }).unwrap_or_default(),
    )?;
    std::fs::rename(&tmp, &target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verify::{Check, CheckKind};

    fn report(risk: Risk, verified: bool, failed: Option<CheckStatus>) -> VerificationReport {
        let mut checks = Vec::new();
        if let Some(status) = failed {
            checks.push(Check {
                kind: CheckKind::Command,
                name: "t".into(),
                status,
                summary: String::new(),
                output: None,
                risk: None,
                findings: Vec::new(),
                reviewer: None,
            });
        }
        VerificationReport {
            risk,
            verified,
            reasons: Vec::new(),
            checks,
            rigor: None,
            rigor_reason: None,
            shots: Vec::new(),
            done: Vec::new(),
        }
    }

    #[test]
    fn only_the_land_levels_ever_land_and_only_up_to_their_ceiling() {
        let cases = [
            (Autonomy::Ask, Risk::Low, false),
            (Autonomy::Review, Risk::Low, false),
            (Autonomy::LandSafe, Risk::Low, true),
            (Autonomy::LandSafe, Risk::Medium, false),
            (Autonomy::LandMost, Risk::Medium, true),
            (Autonomy::LandMost, Risk::High, false),
        ];
        for (level, risk, lands) in cases {
            assert_eq!(
                level.lands(&report(risk, true, None)),
                lands,
                "{level:?} at {risk:?}"
            );
        }
    }

    #[test]
    fn nothing_lands_unverified_or_with_a_broken_check() {
        for level in [Autonomy::LandSafe, Autonomy::LandMost] {
            assert!(!level.lands(&report(Risk::Low, false, None)), "unverified");
            assert!(!level.lands(&report(Risk::Low, true, Some(CheckStatus::Failed))));
            assert!(!level.lands(&report(Risk::Low, true, Some(CheckStatus::Error))));
            assert!(level.lands(&report(Risk::Low, true, Some(CheckStatus::Skipped))));
        }
    }

    #[test]
    fn a_point_that_is_not_met_or_not_settled_keeps_a_change_from_landing() {
        for (status, lands) in [
            (DoneStatus::Met, true),
            (DoneStatus::Unchecked, true),
            (DoneStatus::Unsure, false),
            (DoneStatus::Unmet, false),
        ] {
            let mut report = report(Risk::Low, true, None);
            report.set_done(vec![crate::done::DoneItem {
                text: "it exports".into(),
                status,
                evidence: String::new(),
            }]);
            assert_eq!(Autonomy::LandMost.lands(&report), lands, "{status:?}");
        }
    }

    #[test]
    fn the_level_is_saved_per_project_defaults_to_review_and_a_broken_file_means_ask() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(dir.path()), Autonomy::Review);
        save(dir.path(), Autonomy::Ask).unwrap();
        assert_eq!(load(dir.path()), Autonomy::Ask);
        std::fs::write(dir.path().join(FILE), "not json").unwrap();
        assert_eq!(
            load(dir.path()),
            Autonomy::Ask,
            "a broken file falls back to the most cautious level"
        );
        std::fs::write(dir.path().join(FILE), r#"{"level":"land_most"#).unwrap();
        assert_eq!(load(dir.path()), Autonomy::Ask, "a truncated file too");
        std::fs::remove_file(dir.path().join(FILE)).unwrap();
        std::fs::create_dir(dir.path().join(FILE)).unwrap();
        assert_eq!(
            load(dir.path()),
            Autonomy::Ask,
            "an unreadable path is not a missing file"
        );
    }

    #[test]
    fn levels_parse_the_way_people_type_them() {
        assert_eq!(Autonomy::parse("land-safe"), Some(Autonomy::LandSafe));
        assert_eq!(Autonomy::parse(" ASK "), Some(Autonomy::Ask));
        assert_eq!(Autonomy::parse("yolo"), None);
    }
}
