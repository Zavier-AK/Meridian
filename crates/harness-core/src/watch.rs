//! Watchers: work that starts without being asked.
//!
//! Each pass looks at a few things that usually end in someone saying "can you fix
//! that?": CI going red on the branch you're on, a GitHub issue labelled for Meridian, a
//! reviewer asking for changes on a pull request Meridian opened, and schedules you set.
//! What it finds becomes a finding. In `ask` mode a finding waits in the inbox for a
//! Start; in `auto` mode it starts by itself, unless autonomy is `Ask`.
//!
//! Everything here is deterministic: `gh`, `git` and the clock, no model. It's durable in
//! the plain sense: what was seen, found and run is kept in `.harness/watch-state.json`,
//! so a restart neither repeats a finding nor forgets one waiting for you.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Findings kept, newest first. Older ones only matter as "seen".
const MAX_FINDINGS: usize = 60;
/// Fingerprints remembered, so the same red run or issue is never found twice.
const MAX_SEEN: usize = 600;
/// How much of a failed CI log travels with the task.
const LOG_TAIL_LINES: usize = 60;
const LOG_TAIL_CHARS: usize = 4_000;
/// A schedule missed while the app was closed still runs, if it's this recent.
const CATCH_UP_SECS: i64 = 12 * 60 * 60;

/// What a watcher does with what it finds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Not watched.
    Off,
    /// Found, and put in the inbox to start.
    #[default]
    Ask,
    /// Found and started, unless autonomy is `Ask`.
    Auto,
}

/// Who a schedule's task goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    /// The head agent, as a message: General work, or anything it should plan.
    #[default]
    Head,
    /// A worker in the default role: Build work.
    Build,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schedule {
    pub name: String,
    /// Local time, `HH:MM`.
    pub at: String,
    /// `mon` … `sun`. Empty is every day.
    #[serde(default)]
    pub days: Vec<String>,
    #[serde(default)]
    pub to: Target,
    pub task: String,
    /// A schedule is the person's own instruction, so it starts by itself by default.
    #[serde(default = "auto")]
    pub mode: Mode,
}

fn auto() -> Mode {
    Mode::Auto
}

/// The project's watchers, from `.harness/watchers.json`. Edited in Settings › Watchers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchConfig {
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Minutes between looks at GitHub. Schedules are checked every pass regardless.
    #[serde(default = "default_interval")]
    pub interval_mins: u64,
    /// The latest run of each workflow on the current branch failed.
    #[serde(default)]
    pub ci: Mode,
    /// Open issues with `issue_label`.
    #[serde(default = "off")]
    pub issues: Mode,
    #[serde(default = "default_label")]
    pub issue_label: String,
    /// A reviewer asked for changes on a pull request Meridian opened.
    #[serde(default)]
    pub reviews: Mode,
    #[serde(default)]
    pub schedules: Vec<Schedule>,
}

fn yes() -> bool {
    true
}
fn off() -> Mode {
    Mode::Off
}
fn default_interval() -> u64 {
    10
}
fn default_label() -> String {
    "meridian".into()
}

impl Default for WatchConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_mins: default_interval(),
            ci: Mode::Ask,
            issues: Mode::Off,
            issue_label: default_label(),
            reviews: Mode::Ask,
            schedules: Vec::new(),
        }
    }
}

impl WatchConfig {
    pub fn path(project_root: &Path) -> PathBuf {
        project_root.join(".harness").join("watchers.json")
    }

    /// The saved config, or the defaults when there is none.
    pub fn load(project_root: &Path) -> Result<Self> {
        match std::fs::read_to_string(Self::path(project_root)) {
            Ok(text) => serde_json::from_str(&text).context("reading .harness/watchers.json"),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(err).context("reading .harness/watchers.json"),
        }
    }

    pub fn save(&self, project_root: &Path) -> Result<()> {
        self.validate()?;
        write_json(&Self::path(project_root), self)
    }

    pub fn validate(&self) -> Result<()> {
        if self.interval_mins == 0 {
            anyhow::bail!("check GitHub at least every few minutes: interval must be above 0");
        }
        let mut names = std::collections::HashSet::new();
        for schedule in &self.schedules {
            if schedule.name.trim().is_empty() {
                anyhow::bail!("every schedule needs a name");
            }
            if !names.insert(schedule.name.trim()) {
                anyhow::bail!("two schedules are called `{}`", schedule.name.trim());
            }
            if parse_hhmm(&schedule.at).is_none() {
                anyhow::bail!(
                    "`{}` runs at `{}`, which isn't a time like 09:30",
                    schedule.name,
                    schedule.at
                );
            }
            for day in &schedule.days {
                if weekday(day).is_none() {
                    anyhow::bail!("`{day}` isn't a day: use mon, tue, wed, thu, fri, sat or sun");
                }
            }
            if schedule.task.trim().is_empty() {
                anyhow::bail!("`{}` has no task", schedule.name);
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Ci,
    Issue,
    Review,
    Schedule,
}

/// What starting a finding does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    /// Hand a task to a worker. `None` is the fleet's default role.
    Delegate { role: Option<String>, task: String },
    /// Send the head agent a message.
    Head { text: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum FindingState {
    Waiting,
    Started { worker_id: Option<String> },
    Dismissed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    /// Its fingerprint: the same thing seen again has the same id.
    pub id: String,
    pub source: Source,
    pub title: String,
    /// One line: where, and how bad.
    pub summary: String,
    /// The evidence: a failing log's tail, an issue's text, a review.
    #[serde(default)]
    pub detail: String,
    pub url: Option<String>,
    pub action: Action,
    /// Set when the watcher that found it is in `auto` mode.
    pub auto: bool,
    pub state: FindingState,
    pub found_at: i64,
}

/// What the watchers remember between passes and restarts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchState {
    #[serde(default)]
    pub findings: Vec<Finding>,
    #[serde(default)]
    pub seen: Vec<String>,
    /// Unix seconds of the last look at GitHub.
    #[serde(default)]
    pub last_poll: i64,
    /// Why the last look at GitHub found nothing to look at, when it didn't.
    #[serde(default)]
    pub note: Option<String>,
}

impl WatchState {
    pub fn path(project_root: &Path) -> PathBuf {
        project_root.join(".harness").join("watch-state.json")
    }

    pub fn load(project_root: &Path) -> Self {
        std::fs::read_to_string(Self::path(project_root))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, project_root: &Path) -> Result<()> {
        write_json(&Self::path(project_root), self)
    }

    pub fn has_seen(&self, id: &str) -> bool {
        self.seen.iter().any(|s| s == id)
    }

    /// Keep a new finding, newest first, and remember it was seen.
    pub fn add(&mut self, finding: Finding) {
        self.seen.push(finding.id.clone());
        if self.seen.len() > MAX_SEEN {
            let drop = self.seen.len() - MAX_SEEN;
            self.seen.drain(..drop);
        }
        self.findings.insert(0, finding);
        self.findings.truncate(MAX_FINDINGS);
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Finding> {
        self.findings.iter_mut().find(|f| f.id == id)
    }
}

fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Written aside and renamed, so a crash mid-write never leaves half a file.
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(value)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn clip(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_string();
    }
    let kept: String = text.chars().take(max).collect();
    format!("{kept}…")
}

/// The last lines of a log, within a size a task can carry.
pub fn log_tail(log: &str) -> String {
    let lines: Vec<&str> = log.lines().collect();
    let tail = lines[lines.len().saturating_sub(LOG_TAIL_LINES)..].join("\n");
    let chars: Vec<char> = tail.chars().collect();
    chars[chars.len().saturating_sub(LOG_TAIL_CHARS)..]
        .iter()
        .collect()
}

/// A run of `gh run list` that failed, as the finding it makes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedRun {
    pub run_id: u64,
    pub workflow: String,
    pub title: String,
    pub sha: String,
    pub url: String,
}

/// The workflows whose latest finished run on `branch` failed, from `gh run list
/// --json databaseId,status,conclusion,workflowName,displayTitle,headSha,url`.
///
/// Only the latest run of each workflow counts: an old red run under a newer green one
/// is already fixed. A run still going says nothing yet.
pub fn failed_runs(list: &serde_json::Value) -> Vec<FailedRun> {
    let mut latest: Vec<(&str, &serde_json::Value)> = Vec::new();
    for run in list.as_array().into_iter().flatten() {
        let workflow = run["workflowName"].as_str().unwrap_or("CI");
        // gh lists newest first, so the first of each workflow is its latest.
        if latest.iter().any(|(w, _)| *w == workflow) {
            continue;
        }
        latest.push((workflow, run));
    }
    latest
        .into_iter()
        .filter(|(_, run)| run["status"].as_str() == Some("completed"))
        .filter(|(_, run)| {
            matches!(
                run["conclusion"].as_str(),
                Some("failure" | "timed_out" | "startup_failure")
            )
        })
        .filter_map(|(workflow, run)| {
            Some(FailedRun {
                run_id: run["databaseId"].as_u64()?,
                workflow: workflow.to_string(),
                title: run["displayTitle"].as_str().unwrap_or("").to_string(),
                sha: run["headSha"].as_str().unwrap_or("").to_string(),
                url: run["url"].as_str().unwrap_or("").to_string(),
            })
        })
        .collect()
}

/// A failed run's fingerprint: the workflow at a commit, so re-running the same commit
/// doesn't find it twice, but a new commit that is still red does.
pub fn ci_id(run: &FailedRun) -> String {
    format!("ci:{}:{}", run.workflow, run.sha)
}

pub fn ci_finding(run: &FailedRun, branch: &str, log: &str, auto: bool, now: i64) -> Finding {
    let short = &run.sha[..run.sha.len().min(7)];
    let tail = log_tail(log);
    let task = format!(
        "CI is failing on `{branch}`: the `{workflow}` workflow failed at {short} ({url}).\n\n\
         Find the root cause and fix it. Don't skip, disable or loosen a test to get it green. \
         If the failure isn't caused by this code (an outage, a flaky service), say so with \
         evidence instead of changing anything.\n\nThe end of the failing log:\n```\n{tail}\n```",
        workflow = run.workflow,
        url = run.url,
    );
    Finding {
        id: ci_id(run),
        source: Source::Ci,
        title: format!("CI failing: {} on {branch}", run.workflow),
        summary: format!("{short} · {}", clip(&run.title, 80)),
        detail: tail,
        url: (!run.url.is_empty()).then(|| run.url.clone()),
        action: Action::Delegate { role: None, task },
        auto,
        state: FindingState::Waiting,
        found_at: now,
    }
}

/// Open issues with the watched label, from `gh issue list --json number,title,body,url`.
pub fn issue_findings(list: &serde_json::Value, auto: bool, now: i64) -> Vec<Finding> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(|issue| {
            let number = issue["number"].as_u64()?;
            let title = issue["title"].as_str().unwrap_or("").trim().to_string();
            let body = clip(issue["body"].as_str().unwrap_or(""), 3_000);
            let url = issue["url"].as_str().map(str::to_string);
            let task = format!(
                "Resolve GitHub issue #{number}: {title}\n\n{}\n\nIf the issue is unclear or \
                 already fixed, say what you found instead of guessing.",
                if body.is_empty() {
                    "(no description)"
                } else {
                    &body
                },
            );
            Some(Finding {
                id: format!("issue:{number}"),
                source: Source::Issue,
                title: format!("Issue #{number}: {title}"),
                summary: "Labelled for Meridian".into(),
                detail: body,
                url,
                action: Action::Delegate { role: None, task },
                auto,
                state: FindingState::Waiting,
                found_at: now,
            })
        })
        .collect()
}

/// Pull requests Meridian opened (their branch starts `meridian/`) where the latest
/// review asks for changes, from `gh pr list --json
/// number,title,url,headRefName,reviewDecision,latestReviews`.
///
/// These go to the head agent rather than a worker: the work belongs on the pull
/// request's own branch, and the head agent knows which one that is.
pub fn review_findings(list: &serde_json::Value, auto: bool, now: i64) -> Vec<Finding> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter(|pr| pr["reviewDecision"].as_str() == Some("CHANGES_REQUESTED"))
        .filter(|pr| {
            pr["headRefName"]
                .as_str()
                .is_some_and(|h| h.starts_with("meridian/"))
        })
        .filter_map(|pr| {
            let number = pr["number"].as_u64()?;
            let title = pr["title"].as_str().unwrap_or("").to_string();
            let branch = pr["headRefName"].as_str().unwrap_or("").to_string();
            let review = pr["latestReviews"]
                .as_array()
                .into_iter()
                .flatten()
                .rfind(|r| r["state"].as_str() == Some("CHANGES_REQUESTED"));
            let who = review
                .and_then(|r| r["author"]["login"].as_str())
                .unwrap_or("A reviewer")
                .to_string();
            let when = review
                .and_then(|r| r["submittedAt"].as_str())
                .unwrap_or("")
                .to_string();
            let body = clip(review.and_then(|r| r["body"].as_str()).unwrap_or(""), 2_000);
            let url = pr["url"].as_str().map(str::to_string);
            let text = format!(
                "{who} asked for changes on pull request #{number}, \"{title}\" (branch \
                 `{branch}`, {}).\n\n{}\n\nRead the review and its inline comments with `gh`, \
                 then get the changes made on that branch, and tell me what you did.",
                url.as_deref().unwrap_or(""),
                if body.is_empty() {
                    "(The review has no summary; the asks are in its inline comments.)"
                } else {
                    &body
                },
            );
            Some(Finding {
                id: format!("review:{number}:{when}"),
                source: Source::Review,
                title: format!("Changes asked on #{number}: {title}"),
                summary: format!("{who} · {branch}"),
                detail: body,
                url,
                action: Action::Head { text },
                auto,
                state: FindingState::Waiting,
                found_at: now,
            })
        })
        .collect()
}

pub fn parse_hhmm(text: &str) -> Option<(u8, u8)> {
    let (h, m) = text.trim().split_once(':')?;
    let (h, m): (u8, u8) = (h.parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60).then_some((h, m))
}

fn weekday(text: &str) -> Option<time::Weekday> {
    use time::Weekday::*;
    Some(match text.trim().to_ascii_lowercase().get(..3)? {
        "mon" => Monday,
        "tue" => Tuesday,
        "wed" => Wednesday,
        "thu" => Thursday,
        "fri" => Friday,
        "sat" => Saturday,
        "sun" => Sunday,
        _ => return None,
    })
}

/// The schedules due now, each with the fingerprint of today's run.
///
/// `now` is the person's local time. A run is due once its time has passed today, on one
/// of its days, and for up to twelve hours after, so one missed while the app was shut
/// still happens when it opens, but a 9 AM task doesn't fire at midnight.
pub fn due_schedules<'a>(
    schedules: &'a [Schedule],
    now: time::OffsetDateTime,
    state: &WatchState,
) -> Vec<(&'a Schedule, String)> {
    schedules
        .iter()
        .filter(|s| s.mode != Mode::Off)
        .filter_map(|schedule| {
            let (h, m) = parse_hhmm(&schedule.at)?;
            let on_day = schedule.days.is_empty()
                || schedule
                    .days
                    .iter()
                    .any(|d| weekday(d) == Some(now.weekday()));
            if !on_day {
                return None;
            }
            let at = now.replace_time(time::Time::from_hms(h, m, 0).ok()?);
            let late = (now - at).whole_seconds();
            if !(0..CATCH_UP_SECS).contains(&late) {
                return None;
            }
            let id = format!("schedule:{}:{}", schedule.name.trim(), now.date());
            (!state.has_seen(&id)).then_some((schedule, id))
        })
        .collect()
}

pub fn schedule_finding(schedule: &Schedule, id: String, now: i64) -> Finding {
    let days = if schedule.days.is_empty() {
        "every day".to_string()
    } else {
        schedule.days.join(", ")
    };
    let task = schedule.task.trim().to_string();
    let action = match schedule.to {
        Target::Head => Action::Head {
            text: format!(
                "(Scheduled: \"{}\", {} at {}.)\n\n{task}",
                schedule.name.trim(),
                days,
                schedule.at.trim()
            ),
        },
        Target::Build => Action::Delegate { role: None, task },
    };
    Finding {
        id,
        source: Source::Schedule,
        title: schedule.name.trim().to_string(),
        summary: format!("Scheduled {} at {}", days, schedule.at.trim()),
        detail: schedule.task.trim().to_string(),
        url: None,
        action,
        auto: schedule.mode == Mode::Auto,
        state: FindingState::Waiting,
        found_at: now,
    }
}

/// What one look at GitHub found, before it's deduplicated against what was seen.
#[derive(Debug, Default)]
pub struct GithubLook {
    pub findings: Vec<Finding>,
    pub note: Option<String>,
}

/// Look at GitHub for each watcher that's on. Never fails as a whole: a watcher whose
/// call fails is skipped, and why goes in the note.
pub async fn look_at_github(
    project_root: &Path,
    config: &WatchConfig,
    state: &WatchState,
    now: i64,
) -> GithubLook {
    use crate::publish::{self, GhState};
    let mut look = GithubLook::default();
    if config.ci == Mode::Off && config.issues == Mode::Off && config.reviews == Mode::Off {
        return look;
    }
    match publish::gh_state(project_root).await {
        GhState::Ready => {}
        GhState::Missing => {
            look.note =
                Some("The GitHub CLI (gh) isn't installed, so GitHub isn't watched.".into());
            return look;
        }
        GhState::SignedOut => {
            look.note = Some(
                "The GitHub CLI isn't signed in (gh auth login), so GitHub isn't watched.".into(),
            );
            return look;
        }
    }
    let remote = publish::remote(project_root).await.ok().flatten();
    if remote.as_ref().and_then(|r| r.github.as_ref()).is_none() {
        look.note =
            Some("This project has no GitHub remote, so there's nothing to watch there.".into());
        return look;
    }
    let mut problems = Vec::new();
    let gh_json = |args: Vec<String>| async move {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = publish::run(project_root, "gh", &args, None).await?;
        serde_json::from_str::<serde_json::Value>(&out).context("reading gh's answer")
    };

    if config.ci != Mode::Off {
        match publish::current_branch(project_root).await {
            Ok(Some(branch)) => {
                let args = [
                    "run",
                    "list",
                    "--branch",
                    &branch,
                    "--limit",
                    "20",
                    "--json",
                    "databaseId,status,conclusion,workflowName,displayTitle,headSha,url",
                ];
                match gh_json(args.iter().map(|s| s.to_string()).collect()).await {
                    Ok(list) => {
                        for run in failed_runs(&list) {
                            if state.has_seen(&ci_id(&run)) {
                                continue;
                            }
                            let id = run.run_id.to_string();
                            let log = publish::run(
                                project_root,
                                "gh",
                                &["run", "view", &id, "--log-failed"],
                                None,
                            )
                            .await
                            .unwrap_or_else(|err| format!("(the log couldn't be read: {err:#})"));
                            look.findings.push(ci_finding(
                                &run,
                                &branch,
                                &log,
                                config.ci == Mode::Auto,
                                now,
                            ));
                        }
                    }
                    Err(err) => problems.push(format!("CI: {err:#}")),
                }
            }
            Ok(None) => {}
            Err(err) => problems.push(format!("CI: {err:#}")),
        }
    }

    if config.issues != Mode::Off {
        let label = config.issue_label.trim().to_string();
        let args = vec![
            "issue".into(),
            "list".into(),
            "--state".into(),
            "open".into(),
            "--label".into(),
            label,
            "--limit".into(),
            "20".into(),
            "--json".into(),
            "number,title,body,url".into(),
        ];
        match gh_json(args).await {
            Ok(list) => {
                look.findings
                    .extend(issue_findings(&list, config.issues == Mode::Auto, now))
            }
            Err(err) => problems.push(format!("issues: {err:#}")),
        }
    }

    if config.reviews != Mode::Off {
        let args = [
            "pr",
            "list",
            "--state",
            "open",
            "--limit",
            "30",
            "--json",
            "number,title,url,headRefName,reviewDecision,latestReviews",
        ];
        match gh_json(args.iter().map(|s| s.to_string()).collect()).await {
            Ok(list) => {
                look.findings
                    .extend(review_findings(&list, config.reviews == Mode::Auto, now))
            }
            Err(err) => problems.push(format!("reviews: {err:#}")),
        }
    }

    if !problems.is_empty() {
        look.note = Some(format!(
            "Some watchers couldn't look: {}",
            problems.join("; ")
        ));
    }
    look
}

/// Counts of findings by state, for a status line.
pub fn waiting(state: &WatchState) -> usize {
    state
        .findings
        .iter()
        .filter(|f| f.state == FindingState::Waiting)
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_the_latest_finished_run_of_each_workflow_counts() {
        let list = json!([
            { "databaseId": 3, "status": "in_progress", "conclusion": "", "workflowName": "Docs", "headSha": "ccc", "url": "u3", "displayTitle": "t" },
            { "databaseId": 2, "status": "completed", "conclusion": "failure", "workflowName": "CI", "headSha": "bbbbbbbbb", "url": "u2", "displayTitle": "Fix it" },
            { "databaseId": 1, "status": "completed", "conclusion": "failure", "workflowName": "Docs", "headSha": "aaa", "url": "u1", "displayTitle": "t" },
            { "databaseId": 0, "status": "completed", "conclusion": "success", "workflowName": "CI", "headSha": "zzz", "url": "u0", "displayTitle": "t" }
        ]);
        let failed = failed_runs(&list);
        // Docs' latest is still running, so its older failure says nothing.
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].run_id, 2);
        let finding = ci_finding(&failed[0], "main", "a\nb\nerror: boom", false, 10);
        assert_eq!(finding.id, "ci:CI:bbbbbbbbb");
        assert!(finding.summary.starts_with("bbbbbbb ·"));
        let Action::Delegate { task, .. } = &finding.action else {
            panic!("CI goes to a worker");
        };
        assert!(task.contains("error: boom") && task.contains("Don't skip"));
    }

    #[test]
    fn a_long_log_keeps_its_end() {
        let log: String = (0..500).map(|n| format!("line {n}\n")).collect();
        let tail = log_tail(&log);
        assert!(tail.ends_with("line 499"));
        assert!(!tail.contains("line 10\n"));
        assert!(tail.chars().count() <= LOG_TAIL_CHARS);
    }

    #[test]
    fn reviews_only_on_meridians_own_pull_requests_and_only_when_changes_are_asked() {
        let list = json!([
            { "number": 7, "title": "Add export", "url": "https://github.com/o/r/pull/7", "headRefName": "meridian/builder-add-export", "reviewDecision": "CHANGES_REQUESTED",
              "latestReviews": [{ "author": { "login": "dana" }, "state": "CHANGES_REQUESTED", "body": "Rename the flag", "submittedAt": "2026-12-09T10:00:00Z" }] },
            { "number": 8, "title": "Theirs", "url": "u", "headRefName": "feature/x", "reviewDecision": "CHANGES_REQUESTED", "latestReviews": [] },
            { "number": 9, "title": "Fine", "url": "u", "headRefName": "meridian/y", "reviewDecision": "APPROVED", "latestReviews": [] }
        ]);
        let found = review_findings(&list, false, 0);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, "review:7:2026-12-09T10:00:00Z");
        let Action::Head { text } = &found[0].action else {
            panic!("reviews go to the head agent");
        };
        assert!(text.contains("dana") && text.contains("Rename the flag"));
    }

    #[test]
    fn issues_become_tasks() {
        let list =
            json!([{ "number": 12, "title": "Crash on save", "body": "Steps: …", "url": "u" }]);
        let found = issue_findings(&list, true, 0);
        assert_eq!(found[0].id, "issue:12");
        assert!(found[0].auto);
    }

    fn at(date: time::Date, h: u8, m: u8) -> time::OffsetDateTime {
        date.with_hms(h, m, 0).unwrap().assume_utc()
    }

    #[test]
    fn a_schedule_runs_once_a_day_on_its_days_and_catches_up_the_same_day() {
        let wednesday = time::Date::from_calendar_date(2026, time::Month::December, 9).unwrap();
        let schedule = Schedule {
            name: "Morning".into(),
            at: "09:00".into(),
            days: vec!["mon".into(), "wed".into()],
            to: Target::Head,
            task: "Summarise yesterday".into(),
            mode: Mode::Auto,
        };
        let all = [schedule];
        let mut state = WatchState::default();
        assert!(due_schedules(&all, at(wednesday, 8, 59), &state).is_empty());
        let due = due_schedules(&all, at(wednesday, 14, 0), &state);
        assert_eq!(due.len(), 1, "missed while shut: still runs the same day");
        let finding = schedule_finding(due[0].0, due[0].1.clone(), 0);
        assert!(
            matches!(&finding.action, Action::Head { text } if text.contains("Summarise yesterday"))
        );
        state.add(finding);
        assert!(
            due_schedules(&all, at(wednesday, 15, 0), &state).is_empty(),
            "once a day"
        );
        assert!(due_schedules(&all, at(wednesday, 23, 30), &state).is_empty());
        let thursday = wednesday.next_day().unwrap();
        assert!(
            due_schedules(&all, at(thursday, 10, 0), &state).is_empty(),
            "not its day"
        );
    }

    #[test]
    fn config_rejects_what_would_never_run() {
        let mut config = WatchConfig::default();
        assert!(config.validate().is_ok());
        config.schedules.push(Schedule {
            name: "x".into(),
            at: "25:00".into(),
            days: vec![],
            to: Target::Build,
            task: "t".into(),
            mode: Mode::Auto,
        });
        assert!(config.validate().is_err());
        config.schedules[0].at = "07:30".into();
        config.schedules[0].days = vec!["someday".into()];
        assert!(config.validate().is_err());
        config.schedules[0].days = vec!["Friday".into()];
        assert!(config.validate().is_ok());
    }

    #[test]
    fn state_round_trips_and_remembers_what_it_saw() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = WatchState::default();
        state.add(
            issue_findings(
                &json!([{ "number": 1, "title": "t", "url": "u" }]),
                false,
                0,
            )
            .remove(0),
        );
        state.save(dir.path()).unwrap();
        let loaded = WatchState::load(dir.path());
        assert!(loaded.has_seen("issue:1"));
        assert_eq!(waiting(&loaded), 1);
    }
}
