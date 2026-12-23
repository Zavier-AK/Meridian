//! Metric watchers: a number about the project, read on a schedule, and work started when
//! it goes the wrong way.
//!
//! The person writes a command that prints a number (bundle size, test count, a
//! benchmark, open Sentry errors through a CLI, page weight), when it counts as wrong,
//! and what to do then. Each look runs the command in the project root; the number is the
//! last one it prints on stdout, the same rule as the night shift's metric mode.
//!
//! "Wrong" is a line (`above`, `below`), a slide from the last healthy reading
//! (`regress_pct`, with `better` saying which way is good), or both. A breach is reported
//! once: the same metric does not fire again until a reading is healthy, so a slow fix is
//! not buried under a finding per look. Readings are kept (the last [`MAX_READINGS`]), so
//! the worker is told the trend, not just one number.
//!
//! No model is involved in looking; only acting on a finding costs anything.

use serde::{Deserialize, Serialize};

use crate::night::Direction;
use crate::watch::{Action, Finding, FindingState, Mode, Target};

/// Readings remembered per metric.
pub const MAX_READINGS: usize = 30;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MetricWatch {
    pub name: String,
    /// A shell command run in the project root that prints the number.
    pub command: String,
    #[serde(default = "default_every")]
    pub every_mins: u64,
    /// Wrong when the reading is above this.
    #[serde(default)]
    pub above: Option<f64>,
    /// Wrong when the reading is below this.
    #[serde(default)]
    pub below: Option<f64>,
    /// Wrong when the reading is this many percent worse than the last healthy one.
    #[serde(default)]
    pub regress_pct: Option<f64>,
    /// Which way is good, for `regress_pct`.
    #[serde(default = "default_better")]
    pub better: Direction,
    /// What to do about it, e.g. "Find what made the bundle grow and bring it back down".
    pub task: String,
    /// Build work by default: a number about the code is usually fixed in the code.
    #[serde(default = "build")]
    pub to: Target,
    #[serde(default)]
    pub mode: Mode,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
}

fn default_every() -> u64 {
    60
}
fn default_better() -> Direction {
    Direction::Lower
}
fn build() -> Target {
    Target::Build
}
fn default_timeout() -> u64 {
    300
}

impl MetricWatch {
    pub fn validate(&self) -> anyhow::Result<()> {
        let name = self.name.trim();
        if name.is_empty() {
            anyhow::bail!("every metric needs a name");
        }
        if self.command.trim().is_empty() {
            anyhow::bail!("`{name}` needs a command that prints the number");
        }
        if self.task.trim().is_empty() {
            anyhow::bail!("`{name}` needs a task: what to do when it goes wrong");
        }
        if self.every_mins < 5 {
            anyhow::bail!("`{name}` would run more than every 5 minutes");
        }
        if self.timeout_secs == 0 {
            anyhow::bail!("`{name}` needs a time limit above 0");
        }
        if self.above.is_none() && self.below.is_none() && self.regress_pct.is_none() {
            anyhow::bail!(
                "`{name}` needs a line (above or below) or a slide (regress_pct) to watch for"
            );
        }
        if let (Some(above), Some(below)) = (self.above, self.below) {
            if below >= above {
                anyhow::bail!("`{name}`: below ({below}) must be under above ({above})");
            }
        }
        if self.regress_pct.is_some_and(|p| p <= 0.0 || !p.is_finite()) {
            anyhow::bail!("`{name}`: regress_pct must be a positive percentage");
        }
        Ok(())
    }

    /// Why this reading is wrong, if it is. `healthy` is the last reading that wasn't.
    pub fn breach(&self, value: f64, healthy: Option<f64>) -> Option<String> {
        if let Some(above) = self.above.filter(|a| value > *a) {
            return Some(format!(
                "{} is above the line of {}",
                num(value),
                num(above)
            ));
        }
        if let Some(below) = self.below.filter(|b| value < *b) {
            return Some(format!(
                "{} is below the line of {}",
                num(value),
                num(below)
            ));
        }
        let (pct, base) = (self.regress_pct?, healthy?);
        if base == 0.0 {
            return None;
        }
        let change = (value - base) / base.abs() * 100.0;
        let worse = match self.better {
            Direction::Lower => change,
            Direction::Higher => -change,
        };
        (worse >= pct).then(|| {
            format!(
                "{} is {:.1}% worse than the last healthy reading of {}",
                num(value),
                worse,
                num(base)
            )
        })
    }
}

/// A number as a person would write it: no trailing `.0`.
fn num(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value:.3}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_string()
    }
}

/// One reading.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Reading {
    pub at: i64,
    pub value: f64,
    /// Whether it breached.
    #[serde(default)]
    pub wrong: bool,
}

/// What one metric's looks left behind.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MetricState {
    #[serde(default)]
    pub last_run: i64,
    #[serde(default)]
    pub readings: Vec<Reading>,
    /// Set from the first wrong reading until a healthy one: while set, nothing new fires.
    #[serde(default)]
    pub breached_at: Option<i64>,
    /// Why the last look didn't produce a number, when it didn't.
    #[serde(default)]
    pub note: Option<String>,
}

impl MetricState {
    pub fn last_healthy(&self) -> Option<f64> {
        self.readings
            .iter()
            .rev()
            .find(|r| !r.wrong)
            .map(|r| r.value)
    }

    /// Note a reading. Returns why it fires, when this is the start of a breach.
    pub fn record(&mut self, watch: &MetricWatch, value: f64, now: i64) -> Option<String> {
        let why = watch.breach(value, self.last_healthy());
        self.readings.push(Reading {
            at: now,
            value,
            wrong: why.is_some(),
        });
        if self.readings.len() > MAX_READINGS {
            let extra = self.readings.len() - MAX_READINGS;
            self.readings.drain(..extra);
        }
        self.note = None;
        match why {
            None => {
                self.breached_at = None;
                None
            }
            Some(_) if self.breached_at.is_some() => None,
            Some(why) => {
                self.breached_at = Some(now);
                Some(why)
            }
        }
    }

    /// The last few readings, oldest first, as one line for a brief.
    pub fn trend(&self, count: usize) -> String {
        let from = self.readings.len().saturating_sub(count);
        self.readings[from..]
            .iter()
            .map(|r| num(r.value))
            .collect::<Vec<_>>()
            .join(" → ")
    }
}

/// Whether a metric is due a look.
pub fn due(watch: &MetricWatch, state: Option<&MetricState>, now: i64, force: bool) -> bool {
    watch.mode != Mode::Off
        && (force || state.is_none_or(|s| now - s.last_run >= watch.every_mins as i64 * 60))
}

/// The finding for the start of a breach.
pub fn finding(watch: &MetricWatch, state: &MetricState, why: &str, now: i64) -> Finding {
    let name = watch.name.trim();
    let trend = state.trend(8);
    let text = format!(
        "{task}\n\nThe \"{name}\" metric went wrong: {why}.\nMeasured with `{command}` in the \
         project root (the number is the last one it prints). Recent readings, oldest first: \
         {trend}.\nWhen you are done, run the command again and say what it prints now.",
        task = watch.task.trim(),
        command = watch.command.trim(),
    );
    let action = match watch.to {
        Target::Head => Action::Head { text },
        Target::Build => Action::Delegate {
            role: None,
            task: text,
        },
    };
    Finding {
        id: format!("metric:{name}:{now}"),
        source: crate::watch::Source::Metric,
        title: format!("{name}: {why}"),
        summary: format!("{name} · {trend}"),
        detail: format!("`{}`", watch.command.trim()),
        url: None,
        action,
        auto: watch.mode == Mode::Auto,
        state: FindingState::Waiting,
        found_at: now,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundle() -> MetricWatch {
        MetricWatch {
            name: "Bundle size".into(),
            command: "du -k dist/app.js".into(),
            every_mins: 60,
            above: Some(500.0),
            below: None,
            regress_pct: Some(10.0),
            better: Direction::Lower,
            task: "Bring the bundle back down".into(),
            to: Target::Build,
            mode: Mode::Ask,
            timeout_secs: 60,
        }
    }

    #[test]
    fn a_line_or_a_slide_is_a_breach() {
        let watch = bundle();
        assert_eq!(watch.breach(400.0, Some(390.0)), None);
        assert!(watch
            .breach(501.0, None)
            .unwrap()
            .contains("above the line of 500"));
        let slide = watch.breach(450.0, Some(400.0)).unwrap();
        assert!(
            slide.contains("12.5% worse than the last healthy reading of 400"),
            "{slide}"
        );
        // Higher is better: a drop is the slide.
        let tests = MetricWatch {
            above: None,
            better: Direction::Higher,
            ..bundle()
        };
        assert!(tests.breach(80.0, Some(100.0)).is_some());
        assert!(tests.breach(120.0, Some(100.0)).is_none());
    }

    #[test]
    fn a_breach_fires_once_until_a_healthy_reading() {
        let watch = bundle();
        let mut state = MetricState::default();
        assert!(state.record(&watch, 400.0, 1).is_none());
        assert!(state.record(&watch, 520.0, 2).is_some());
        assert!(
            state.record(&watch, 530.0, 3).is_none(),
            "still the same breach"
        );
        assert!(state.record(&watch, 410.0, 4).is_none());
        assert!(state.record(&watch, 600.0, 5).is_some(), "a new breach");
        // Measured against the last healthy reading, not the last wrong one.
        assert_eq!(state.last_healthy(), Some(410.0));
        assert_eq!(state.trend(3), "530 → 410 → 600");
    }

    #[test]
    fn readings_are_capped() {
        let watch = bundle();
        let mut state = MetricState::default();
        for i in 0..(MAX_READINGS as i64 + 5) {
            state.record(&watch, 100.0, i);
        }
        assert_eq!(state.readings.len(), MAX_READINGS);
        assert_eq!(state.readings[0].at, 5);
    }

    #[test]
    fn a_metric_needs_a_command_a_task_and_something_to_watch_for() {
        assert!(bundle().validate().is_ok());
        for bad in [
            MetricWatch {
                command: " ".into(),
                ..bundle()
            },
            MetricWatch {
                task: "".into(),
                ..bundle()
            },
            MetricWatch {
                above: None,
                regress_pct: None,
                ..bundle()
            },
            MetricWatch {
                below: Some(600.0),
                ..bundle()
            },
            MetricWatch {
                every_mins: 1,
                ..bundle()
            },
            MetricWatch {
                regress_pct: Some(-3.0),
                ..bundle()
            },
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_finding_carries_the_task_the_reason_and_the_trend() {
        let watch = bundle();
        let mut state = MetricState::default();
        state.record(&watch, 400.0, 1);
        let why = state.record(&watch, 520.0, 2).unwrap();
        let finding = finding(&watch, &state, &why, 2);
        assert_eq!(finding.id, "metric:Bundle size:2");
        let Action::Delegate { task, .. } = &finding.action else {
            panic!("build work goes to a worker")
        };
        assert!(task.starts_with("Bring the bundle back down"));
        assert!(task.contains("400 → 520"), "{task}");
        assert!(task.contains("`du -k dist/app.js`"));
        assert!(!finding.auto);
    }
}
