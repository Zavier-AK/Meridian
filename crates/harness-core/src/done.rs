//! What "done" means for a task, agreed before the work starts and measured after it.
//!
//! A reviewer that is only asked "is anything wrong here?" passes a tidy change that does
//! half of what was wanted. So whoever delegates the work writes down, before it starts,
//! the few points that make it finished. The worker is given them, the reviewer has to
//! answer each one, and the merge card shows the answers.
//!
//! The list lives in the task text itself, as a `Done when:` section, rather than in a
//! field beside it. Everything that already carries the task then carries the list too:
//! the approval card (where the person can edit it), the worker's brief, the event log a
//! restart restores from, a revision, the pull request's description.
//!
//! A point is never taken as met on the worker's word. A point that is one of the
//! project's own `[verify] commands` passing is settled by running it; anything else needs
//! a reviewer, and with none it is shown as not checked. Commands are only ever the
//! person's: one written into a point by an agent is not run.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::verify::{Check, CheckKind, CheckStatus, Risk, VerificationReport};

const HEADING: &str = "Done when:";

/// Opens what earlier plan steps reported, below a step's own task. Those reports are
/// other agents' words: a list in one of them is not this task's.
pub const HANDOVER: &str = "This builds on earlier steps of the same plan";

/// What a worker with a list is told about it.
pub const WORKER_NOTE: &str = "\n\nThe \"Done when\" points above were agreed before you \
started, and a reviewer checks each one. In your report, say for each point whether it is \
met and how you checked. If one is wrong or can't be met, say so plainly rather than \
working around it.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DoneStatus {
    Met,
    Unmet,
    /// A reviewer looked and could not tell.
    Unsure,
    /// Nothing looked: no reviewer ran.
    Unchecked,
}

/// One agreed point, and how the change measured up to it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DoneItem {
    pub text: String,
    pub status: DoneStatus,
    /// What shows it, or what is missing.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub evidence: String,
}

/// A reviewer's answer on one point, by its position in the list.
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    pub index: usize,
    pub status: DoneStatus,
    pub evidence: String,
}

/// `task` with `points` as its `Done when:` section. Points it already lists are not
/// repeated; with nothing to add it comes back as it was.
pub fn with_points(task: &str, points: &[String]) -> String {
    let mut known = points_of(task);
    let mut added = String::new();
    for point in points {
        let point = point.split_whitespace().collect::<Vec<_>>().join(" ");
        let point = bullet(&point).unwrap_or(&point).to_string();
        if point.is_empty() || known.contains(&point) {
            continue;
        }
        added.push_str(&format!("\n- {point}"));
        known.push(point);
    }
    if added.is_empty() {
        return task.to_string();
    }
    format!("{}\n\n{HEADING}{added}", task.trim_end())
}

/// The points a task lists under `Done when:`, however the heading is dressed up, since
/// the person and the head agent both write it by hand too.
pub fn points_of(task: &str) -> Vec<String> {
    let own = task
        .find(&format!("\n{HANDOVER}"))
        .map_or(task, |at| &task[..at]);
    let mut points: Vec<String> = Vec::new();
    let mut inside = false;
    // Whether the line above was part of a point, so an indented one carries it on.
    let mut open = false;
    for line in own.lines() {
        if is_heading(line) {
            (inside, open) = (true, false);
        } else if !inside {
            continue;
        } else if line.trim().is_empty() {
            open = false;
        } else if let Some(point) = bullet(line.trim()) {
            open = !point.is_empty();
            if open {
                points.push(point.to_string());
            }
        } else if open && line.starts_with([' ', '\t']) {
            if let Some(last) = points.last_mut() {
                last.push(' ');
                last.push_str(line.trim());
            }
        } else {
            inside = false;
        }
    }
    let mut seen = std::collections::HashSet::new();
    points.retain(|point| seen.insert(point.clone()));
    points
}

fn is_heading(line: &str) -> bool {
    line.trim()
        .trim_matches(|c: char| matches!(c, '#' | '*' | '_' | ':') || c.is_whitespace())
        .eq_ignore_ascii_case("done when")
}

/// The text of a list item: `- x`, `* x`, `• x`, `1. x`, `- [ ] x`.
fn bullet(line: &str) -> Option<&str> {
    let rest = ["- ", "* ", "• "]
        .iter()
        .find_map(|mark| line.strip_prefix(mark))
        .or_else(|| {
            let rest = line.trim_start_matches(|c: char| c.is_ascii_digit());
            (rest.len() < line.len())
                .then(|| rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")))
                .flatten()
        })?
        .trim();
    Some(
        ["[ ]", "[x]", "[X]"]
            .iter()
            .find_map(|mark| rest.strip_prefix(mark))
            .unwrap_or(rest)
            .trim(),
    )
}

/// The one of `commands` a point quotes in backticks, and whether the point says nothing
/// more than that it passes.
fn command_in<'a>(point: &str, commands: &'a [String]) -> Option<(&'a str, bool)> {
    const FILLER: &[&str] = &[
        "pass", "passes", "succeeds", "is", "green", "still", "runs", "run", "cleanly", "clean",
        "exits", "with", "0", "and",
    ];
    commands.iter().find_map(|command| {
        let quoted = format!("`{}`", command.trim());
        point.contains(&quoted).then(|| {
            let bare = point.replace(&quoted, " ").to_ascii_lowercase();
            let only = bare
                .split(|c: char| !c.is_ascii_alphanumeric())
                .filter(|word| !word.is_empty())
                .all(|word| FILLER.contains(&word));
            (command.as_str(), only)
        })
    })
}

/// Whether running `commands` answers every point, so no reviewer is needed for them.
pub fn settled_by_commands(points: &[String], commands: &[String]) -> bool {
    points
        .iter()
        .all(|point| command_in(point, commands).is_some_and(|(_, only)| only))
}

/// What a reviewer is asked about the list. Empty without one.
pub fn review_section(points: &[String]) -> String {
    if points.is_empty() {
        return String::new();
    }
    let mut out = String::from("Before the work began, it was agreed that done means:\n");
    for (index, point) in points.iter().enumerate() {
        out.push_str(&format!("{}. {point}\n", index + 1));
    }
    out.push_str(
        "Judge every point from the code itself; the worker saying so is not evidence. \"no\" \
         is for a point you can show is not met, \"unsure\" for one you cannot settle from \
         here. Add a \"done\" list to your JSON object with one entry per point:\n\
         \"done\": [{\"item\": <its number>, \"met\": \"yes\" | \"no\" | \"unsure\", \
         \"evidence\": \"<one short sentence: where it is done, or what is missing>\"}]\n\n",
    );
    out
}

/// A reviewer's `done` list. Read loosely, entry by entry: a malformed one is left out,
/// and its point then counts as one the reviewer didn't settle.
pub fn parse_answers(done: &Value) -> Vec<Answer> {
    let Some(entries) = done.as_array() else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|entry| {
            let item = entry.get("item")?;
            let number = item
                .as_u64()
                .or_else(|| item.as_str()?.trim().parse().ok())?;
            let status = match entry.get("met")? {
                Value::Bool(true) => DoneStatus::Met,
                Value::Bool(false) => DoneStatus::Unmet,
                Value::String(word) => match word.trim().to_ascii_lowercase().as_str() {
                    "yes" | "true" | "met" => DoneStatus::Met,
                    "no" | "false" | "unmet" => DoneStatus::Unmet,
                    _ => DoneStatus::Unsure,
                },
                _ => DoneStatus::Unsure,
            };
            Some(Answer {
                index: usize::try_from(number).ok()?.checked_sub(1)?,
                status,
                evidence: entry
                    .get("evidence")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    .to_string(),
            })
        })
        .collect()
}

/// Every point with its outcome. `reviews` holds the answers of each reviewer that gave a
/// verdict, in order. A later one overrules an earlier one, as its verdict does, except
/// that "unsure" doesn't erase an answer. A project command that failed settles a point
/// that quotes it, whatever a reviewer said.
pub fn measure(points: &[String], checks: &[Check], reviews: &[Vec<Answer>]) -> Vec<DoneItem> {
    let ran: Vec<&Check> = checks
        .iter()
        .filter(|c| c.kind == CheckKind::Command)
        .collect();
    let commands: Vec<String> = ran.iter().map(|c| c.name.clone()).collect();
    points
        .iter()
        .enumerate()
        .map(|(index, text)| {
            let item = |status, evidence: String| DoneItem {
                text: text.clone(),
                status,
                evidence,
            };
            if let Some((command, only)) = command_in(text, &commands) {
                let check = ran.iter().find(|c| c.name == command);
                match check.map(|c| c.status) {
                    Some(CheckStatus::Failed) => {
                        let how = check.map(|c| c.summary.as_str()).unwrap_or_default();
                        return item(DoneStatus::Unmet, format!("`{command}` {how}"));
                    }
                    Some(CheckStatus::Passed) if only => {
                        return item(DoneStatus::Met, format!("`{command}` passed"));
                    }
                    _ => {}
                }
            }
            let answers = || reviews.iter().flatten().filter(|a| a.index == index);
            let settled = answers()
                .rfind(|a| a.status != DoneStatus::Unsure)
                .or_else(|| answers().next_back());
            match settled {
                Some(answer) => item(answer.status, answer.evidence.clone()),
                None if reviews.is_empty() => {
                    item(DoneStatus::Unchecked, "no reviewer looked at this".into())
                }
                None => item(DoneStatus::Unsure, "the reviewer didn't say".into()),
            }
        })
        .collect()
}

impl VerificationReport {
    /// Put the measured list on the report. A point that isn't met makes the change at
    /// least medium risk, however clean the code is, and leads its reasons.
    pub fn set_done(&mut self, done: Vec<DoneItem>) {
        let unmet: Vec<String> = done
            .iter()
            .filter(|d| d.status == DoneStatus::Unmet)
            .map(|d| format!("not done: {}", d.text))
            .collect();
        if !unmet.is_empty() {
            self.risk = self.risk.max(Risk::Medium);
        }
        self.reasons.splice(0..0, unmet);
        let open = done
            .iter()
            .filter(|d| matches!(d.status, DoneStatus::Unsure | DoneStatus::Unchecked))
            .count();
        if open > 0 {
            self.reasons.push(format!(
                "{open} of {} \"done\" points not confirmed",
                done.len()
            ));
        }
        self.done = done;
    }

    /// The points a check or a reviewer found not met.
    pub fn unmet(&self) -> impl Iterator<Item = &DoneItem> {
        self.done.iter().filter(|d| d.status == DoneStatus::Unmet)
    }

    /// "2 of 3 done", or nothing when no list was agreed.
    pub fn done_line(&self) -> Option<String> {
        let met = self
            .done
            .iter()
            .filter(|d| d.status == DoneStatus::Met)
            .count();
        (!self.done.is_empty()).then(|| format!("{met} of {} done", self.done.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn points(list: &[&str]) -> Vec<String> {
        list.iter().map(|p| p.to_string()).collect()
    }

    fn command(name: &str, status: CheckStatus) -> Check {
        Check {
            kind: CheckKind::Command,
            name: name.into(),
            status,
            summary: "failed (exit 1)".into(),
            output: None,
            risk: None,
            findings: Vec::new(),
            reviewer: None,
        }
    }

    fn answer(index: usize, status: DoneStatus) -> Answer {
        Answer {
            index,
            status,
            evidence: "seen".into(),
        }
    }

    #[test]
    fn points_go_into_the_task_and_come_back_out() {
        let task = with_points(
            "Add an export button.\n",
            &points(&[
                "- it saves\n  a CSV",
                "",
                "`npm test` passes",
                "it saves a CSV",
            ]),
        );
        assert_eq!(
            task,
            "Add an export button.\n\nDone when:\n- it saves a CSV\n- `npm test` passes"
        );
        assert_eq!(
            points_of(&task),
            points(&["it saves a CSV", "`npm test` passes"])
        );
        // Written twice, once by hand and once in the field: listed once.
        assert_eq!(with_points(&task, &points(&["it saves a CSV"])), task);
        assert_eq!(with_points("Just do it", &[]), "Just do it");
    }

    #[test]
    fn a_hand_written_list_is_read_and_ends_where_it_ends() {
        let task =
            "Fix it.\n\n## Done when\n\n1. one thing\n   carried on\n- [ ] another\n* third\n\n\
                    Notes:\n- not a point";
        assert_eq!(
            points_of(task),
            points(&["one thing carried on", "another", "third"])
        );
        assert!(points_of("Say when you are done when it works\n- no").is_empty());
        assert!(points_of("").is_empty());
    }

    #[test]
    fn a_list_in_an_earlier_steps_report_is_not_this_tasks() {
        let handover = format!("{HANDOVER}, which have landed.\n\nDone when:\n- theirs");
        assert!(points_of(&format!("Build on it.\n\n{handover}")).is_empty());
        let own = with_points("Build on it.", &points(&["ours"]));
        assert_eq!(
            points_of(&format!("{own}\n\n{handover}")),
            points(&["ours"])
        );
    }

    #[test]
    fn a_projects_own_command_settles_a_point_but_only_that_it_passes() {
        let commands = points(&["npm test"]);
        assert!(settled_by_commands(
            &points(&["`npm test` still passes"]),
            &commands
        ));
        assert!(!settled_by_commands(
            &points(&["`npm test` covers export"]),
            &commands
        ));
        assert!(!settled_by_commands(
            &points(&["`rm -rf /` passes"]),
            &commands
        ));

        let list = points(&["`npm test` passes", "`npm test` covers export"]);
        let passed = measure(&list, &[command("npm test", CheckStatus::Passed)], &[]);
        assert_eq!(passed[0].status, DoneStatus::Met);
        assert_eq!(passed[1].status, DoneStatus::Unchecked);
        let failed = measure(
            &list,
            &[command("npm test", CheckStatus::Failed)],
            &[vec![answer(0, DoneStatus::Met), answer(1, DoneStatus::Met)]],
        );
        assert!(failed.iter().all(|d| d.status == DoneStatus::Unmet));
        assert_eq!(failed[0].evidence, "`npm test` failed (exit 1)");
    }

    #[test]
    fn the_last_reviewer_to_settle_a_point_decides_it() {
        use DoneStatus::*;
        let list = points(&["a", "b", "c", "d"]);
        let done = measure(
            &list,
            &[],
            &[
                vec![answer(0, Unmet), answer(1, Unmet), answer(2, Unsure)],
                vec![answer(0, Met), answer(1, Unsure), answer(9, Unmet)],
            ],
        );
        let got: Vec<DoneStatus> = done.iter().map(|d| d.status).collect();
        assert_eq!(got, [Met, Unmet, Unsure, Unsure]);
        assert_eq!(done[3].evidence, "the reviewer didn't say");
    }

    #[test]
    fn answers_are_read_however_they_are_spelled() {
        let done = serde_json::json!([
            {"item": 1, "met": "Yes", "evidence": " src/a.rs "},
            {"item": "2", "met": false},
            {"item": 3, "met": "partly"},
            {"item": 0, "met": "yes"},
            {"met": "yes"},
            "nonsense",
        ]);
        let got: Vec<_> = parse_answers(&done)
            .into_iter()
            .map(|a| (a.index, a.status, a.evidence))
            .collect();
        assert_eq!(
            got,
            [
                (0, DoneStatus::Met, "src/a.rs".to_string()),
                (1, DoneStatus::Unmet, String::new()),
                (2, DoneStatus::Unsure, String::new()),
            ]
        );
        assert!(parse_answers(&Value::Null).is_empty());
    }
}
