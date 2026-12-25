//! Cross-provider review: a change is reviewed by a model from another vendor than the
//! one that wrote it.
//!
//! A model reviewing its own family's work shares its blind spots: the same habits that
//! produced a bug make it look fine. So when the first reviewer comes from the builder's
//! vendor, and another vendor's reviewer can run (Codex installed and signed in, say),
//! that one reviews instead. Nothing to set up: the default fleet's `reviewer` role is
//! Codex, so this switches on the day the `codex` CLI appears on PATH. A thorough change
//! with no reviewer configured gets one the same way.
//!
//! Local models (and the test stand-in) are never picked here: they are a cheap first pass, not an independent
//! frontier opinion, and a person who configured one as the reviewer chose it on
//! purpose.

use std::collections::BTreeMap;

use crate::roles::{Isolation, Provider, Role};

/// `provider_opts.vendor` names a role's vendor outright, for a backend whose config
/// cannot say (an OpenAI-compatible server that is really a hosted model, say).
pub const VENDOR_KEY: &str = "vendor";

/// Which vendor's model a role runs, as far as its config says.
pub fn family(role: &Role) -> String {
    if let Some(vendor) = role.provider_opts.get(VENDOR_KEY) {
        return vendor.to_ascii_lowercase();
    }
    match role.provider {
        Provider::Claude => "anthropic".into(),
        Provider::Codex => {
            if role.provider_opts.contains_key("model_provider") {
                "local".into()
            } else {
                "openai".into()
            }
        }
        // Spelled as OpenRouter spells it, so Gemini is one vendor whichever way it runs.
        Provider::Antigravity => "google".into(),
        // OpenRouter model ids name their vendor: `anthropic/claude-…`, `openai/gpt-…`.
        Provider::Openrouter => role
            .model
            .as_deref()
            .and_then(|model| model.split_once('/'))
            .map(|(vendor, _)| vendor.to_ascii_lowercase())
            .unwrap_or_else(|| "openrouter".into()),
        Provider::OpenaiCompat => "local".into(),
        // A stand-in for tests: no vendor's opinion at all, unless `vendor` says otherwise.
        Provider::Mock => "mock".into(),
    }
}

/// Whether a role can review at all: it must not be able to change what it judges, and
/// a CLI reviewer needs the checkout to read.
fn can_review(role: &Role) -> bool {
    match role.isolation {
        Isolation::Readonly => true,
        Isolation::None => role.provider == Provider::OpenaiCompat,
        _ => false,
    }
}

/// Roles that could review a change written by `builder`, from another vendor, best
/// first: CLI reviewers (which read the whole checkout) before chat-only ones, then by
/// name so the choice is the same every time.
pub fn candidates(builder: &Role, roles: &BTreeMap<String, Role>) -> Vec<String> {
    let own = family(builder);
    let mut found: Vec<(&String, &Role)> = roles
        .iter()
        .filter(|(_, role)| can_review(role))
        .filter(|(_, role)| {
            let theirs = family(role);
            theirs != own && theirs != "local" && theirs != "mock"
        })
        .collect();
    found.sort_by_key(|(name, role)| (role.isolation != Isolation::Readonly, name.to_string()));
    found.into_iter().map(|(name, _)| name.clone()).collect()
}

/// What to do about the first review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// Keep the configured reviewer (or none).
    Keep,
    /// Look for another vendor's reviewer among these, in order; the first that can run
    /// reviews. `instead_of` is the configured reviewer it replaces, if any.
    Try {
        names: Vec<String>,
        instead_of: Option<String>,
    },
}

/// Whether the first review should come from another vendor, and who could give it.
///
/// - The configured reviewer is already another vendor, or a local model: keep it.
/// - It is the builder's own vendor: try another.
/// - There is none, and the change is thorough: try another, so a risky change is
///   never only looked at by the person.
pub fn plan(
    builder: Option<&Role>,
    reviewer: Option<&Role>,
    thorough: bool,
    roles: &BTreeMap<String, Role>,
    reviewer_name: Option<&str>,
) -> Plan {
    let Some(builder) = builder else {
        return Plan::Keep;
    };
    let wanted = match reviewer {
        Some(reviewer) => family(reviewer) == family(builder),
        None => thorough,
    };
    if !wanted {
        return Plan::Keep;
    }
    let names = candidates(builder, roles);
    if names.is_empty() {
        return Plan::Keep;
    }
    Plan::Try {
        names,
        instead_of: reviewer_name.map(str::to_string),
    }
}

/// The line on the card saying why this reviewer looked.
pub fn why(builder: &Role, reviewer: &Role, instead_of: Option<&str>) -> String {
    let from = family(builder);
    let to = family(reviewer);
    match instead_of {
        Some(name) => {
            format!("{to} reviewed {from}'s work instead of `{name}`, for a second vendor's eye")
        }
        None => {
            format!("{to} reviewed {from}'s work: a thorough change gets a second vendor's eye")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn role(provider: &str, model: Option<&str>, isolation: &str, opts: &str) -> Role {
        let model = model
            .map(|m| format!("model = \"{m}\"\n"))
            .unwrap_or_default();
        toml::from_str(&format!(
            "provider = \"{provider}\"\n{model}isolation = \"{isolation}\"\n{opts}"
        ))
        .unwrap()
    }

    fn fleet() -> BTreeMap<String, Role> {
        BTreeMap::from([
            (
                "builder".into(),
                role("claude", Some("sonnet"), "worktree", ""),
            ),
            (
                "architect".into(),
                role("claude", Some("opus"), "readonly", ""),
            ),
            ("reviewer".into(), role("codex", None, "readonly", "")),
            (
                "tester".into(),
                role(
                    "codex",
                    Some("qwen/qwen3-coder-30b"),
                    "readonly",
                    "provider_opts = { model_provider = \"lmstudio\" }",
                ),
            ),
            (
                "local".into(),
                role(
                    "openai_compat",
                    Some("qwen"),
                    "none",
                    "base_url = \"http://localhost:1234/v1\"",
                ),
            ),
            ("codex_builder".into(), role("codex", None, "worktree", "")),
        ])
    }

    #[test]
    fn vendors_are_told_apart() {
        let f = fleet();
        assert_eq!(family(&f["builder"]), "anthropic");
        assert_eq!(family(&f["reviewer"]), "openai");
        assert_eq!(family(&f["tester"]), "local");
        assert_eq!(family(&f["local"]), "local");
        let routed = role("openrouter", Some("google/gemini-3-pro"), "readonly", "");
        assert_eq!(family(&routed), "google");
    }

    #[test]
    fn claude_work_reviewed_by_claude_goes_to_codex() {
        let f = fleet();
        let plan = plan(
            Some(&f["builder"]),
            Some(&f["architect"]),
            false,
            &f,
            Some("architect"),
        );
        assert_eq!(
            plan,
            Plan::Try {
                names: vec!["reviewer".into()],
                instead_of: Some("architect".into())
            }
        );
    }

    #[test]
    fn codex_work_is_reviewed_by_claude() {
        let f = fleet();
        let plan = plan(
            Some(&f["codex_builder"]),
            Some(&f["reviewer"]),
            false,
            &f,
            Some("reviewer"),
        );
        assert_eq!(
            plan,
            Plan::Try {
                names: vec!["architect".into()],
                instead_of: Some("reviewer".into())
            }
        );
    }

    #[test]
    fn a_chosen_local_or_other_vendor_reviewer_is_kept() {
        let f = fleet();
        assert_eq!(
            plan(
                Some(&f["builder"]),
                Some(&f["tester"]),
                true,
                &f,
                Some("tester")
            ),
            Plan::Keep
        );
        assert_eq!(
            plan(
                Some(&f["builder"]),
                Some(&f["reviewer"]),
                true,
                &f,
                Some("reviewer")
            ),
            Plan::Keep
        );
    }

    #[test]
    fn no_reviewer_gets_one_only_when_thorough() {
        let f = fleet();
        assert_eq!(plan(Some(&f["builder"]), None, false, &f, None), Plan::Keep);
        assert_eq!(
            plan(Some(&f["builder"]), None, true, &f, None),
            Plan::Try {
                names: vec!["reviewer".into()],
                instead_of: None
            }
        );
    }

    #[test]
    fn a_fleet_of_one_vendor_keeps_its_reviewer() {
        let mut f = fleet();
        f.remove("reviewer");
        assert_eq!(
            plan(
                Some(&f["builder"]),
                Some(&f["architect"]),
                true,
                &f,
                Some("architect")
            ),
            Plan::Keep
        );
    }

    #[test]
    fn the_reason_names_both_vendors() {
        let f = fleet();
        let line = why(&f["builder"], &f["reviewer"], Some("architect"));
        assert!(
            line.contains("openai") && line.contains("anthropic") && line.contains("architect"),
            "{line}"
        );
    }
}
