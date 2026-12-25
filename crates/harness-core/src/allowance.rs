//! Sending work where there is allowance left.
//!
//! Rate limits, not dollars, are what runs out on a subscription. A role can name a
//! `fallback_role`; until now that was used only once its provider had already refused
//! (rate-limited). This looks ahead: when the role's provider has used most of its
//! five-hour window and the fallback has clearly more room (another subscription with a
//! lower figure, or a local model, which has no window at all), the worker goes to the
//! fallback before the wall is hit. The head agent stays where it is: this is for
//! workers only.
//!
//! It never moves work *to* something billed per token (OpenRouter, a remote API): that
//! would turn a quota question into a money one, which is the person's call. It never
//! moves work on a guess either: a provider whose figure is missing or stale is not
//! assumed to have room.

use crate::quota::QuotaWindow;
use crate::roles::{Provider, Role};

/// How a role's use is paid for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Meter {
    /// A subscription with a five-hour window, by provider (`claude`, `codex`, `antigravity`).
    Subscription(&'static str),
    /// Runs on this machine: no window to run out of.
    Local,
    /// Billed per token.
    PayPerUse,
}

fn is_local_url(url: &str) -> bool {
    let rest = url
        .trim()
        .trim_start_matches("http://")
        .trim_start_matches("https://");
    let host = rest.split(['/', ':']).next().unwrap_or_default();
    matches!(host, "localhost" | "127.0.0.1" | "0.0.0.0" | "[::1]") || host.ends_with(".local")
}

pub fn meter(role: &Role) -> Meter {
    match role.provider {
        Provider::Claude => Meter::Subscription("claude"),
        Provider::Codex => {
            let local = role
                .provider_opts
                .get("model_provider")
                .map(String::as_str)
                .is_some_and(|p| matches!(p, "ollama" | "lmstudio"));
            if local {
                Meter::Local
            } else {
                Meter::Subscription("codex")
            }
        }
        Provider::Antigravity => Meter::Subscription("antigravity"),
        Provider::OpenaiCompat if role.base_url.as_deref().is_some_and(is_local_url) => {
            Meter::Local
        }
        Provider::OpenaiCompat | Provider::Openrouter => Meter::PayPerUse,
        Provider::Mock => Meter::Local,
    }
}

/// The five-hour figure, if the window hasn't already reset.
pub fn five_hour_used(windows: &[QuotaWindow], now: i64) -> Option<f64> {
    let window = windows.iter().find(|w| w.label == "5h")?;
    if window.resets_at.is_some_and(|at| at <= now) {
        return Some(0.0); // a new window, whatever the old figure said
    }
    Some(window.used_percent)
}

/// How much lower another subscription's figure must be to be worth moving to.
pub const MARGIN_POINTS: f64 = 15.0;

/// Whether to send the work to the fallback, and why. `used` gives each meter's
/// five-hour figure, `None` when unknown.
pub fn shift(
    primary: &Meter,
    primary_used: Option<f64>,
    fallback: &Meter,
    fallback_used: Option<f64>,
    shift_at_percent: u8,
) -> Option<String> {
    if shift_at_percent == 0 {
        return None;
    }
    let Meter::Subscription(from) = primary else {
        return None;
    };
    let used = primary_used?;
    if used < f64::from(shift_at_percent) {
        return None;
    }
    match fallback {
        Meter::Local => Some(format!(
            "{from}'s five-hour window is {used:.0}% used; the local model has no window"
        )),
        Meter::Subscription(to) if to != from => {
            let other = fallback_used?;
            (other + MARGIN_POINTS <= used).then(|| {
                format!("{from}'s five-hour window is {used:.0}% used, {to}'s {other:.0}%")
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roles::RoleRegistry;

    fn roles() -> RoleRegistry {
        RoleRegistry::from_toml(
            r#"
default_role = "builder"
[roles.builder]
provider = "claude"
isolation = "worktree"
[roles.codex_builder]
provider = "codex"
isolation = "worktree"
[roles.qwen]
provider = "codex"
isolation = "worktree"
provider_opts = { model_provider = "lmstudio" }
[roles.gemini]
provider = "antigravity"
model = "gemini-4-argon"
isolation = "worktree"
[roles.quick]
provider = "openai_compat"
base_url = "http://localhost:1234/v1"
isolation = "none"
[roles.router]
provider = "openrouter"
model = "qwen/qwen3-coder"
isolation = "worktree"
"#,
        )
        .unwrap()
    }

    #[test]
    fn roles_are_metered_by_how_they_are_paid_for() {
        let r = roles();
        assert_eq!(meter(&r.roles["builder"]), Meter::Subscription("claude"));
        assert_eq!(
            meter(&r.roles["codex_builder"]),
            Meter::Subscription("codex")
        );
        assert_eq!(
            meter(&r.roles["gemini"]),
            Meter::Subscription("antigravity")
        );
        assert_eq!(meter(&r.roles["qwen"]), Meter::Local);
        assert_eq!(meter(&r.roles["quick"]), Meter::Local);
        assert_eq!(meter(&r.roles["router"]), Meter::PayPerUse);
    }

    #[test]
    fn work_moves_only_toward_clearly_more_room_and_never_toward_a_bill() {
        let claude = Meter::Subscription("claude");
        let codex = Meter::Subscription("codex");
        // Under the line: stays.
        assert!(shift(&claude, Some(60.0), &Meter::Local, None, 70).is_none());
        // Over it: local takes it.
        assert!(shift(&claude, Some(80.0), &Meter::Local, None, 70)
            .unwrap()
            .contains("80% used"));
        // Another subscription only with a known, clearly lower figure.
        assert!(shift(&claude, Some(80.0), &codex, Some(20.0), 70).is_some());
        assert!(shift(&claude, Some(80.0), &codex, Some(70.0), 70).is_none());
        assert!(shift(&claude, Some(80.0), &codex, None, 70).is_none());
        // Never to pay-per-use, never on an unknown figure, never when turned off.
        assert!(shift(&claude, Some(95.0), &Meter::PayPerUse, None, 70).is_none());
        assert!(shift(&claude, None, &Meter::Local, None, 70).is_none());
        assert!(shift(&claude, Some(95.0), &Meter::Local, None, 0).is_none());
    }

    #[test]
    fn a_window_past_its_reset_counts_as_empty() {
        let windows = vec![QuotaWindow {
            label: "5h".into(),
            used_percent: 90.0,
            resets_at: Some(100),
        }];
        assert_eq!(five_hour_used(&windows, 50), Some(90.0));
        assert_eq!(five_hour_used(&windows, 150), Some(0.0));
        assert_eq!(five_hour_used(&[], 50), None);
    }
}
