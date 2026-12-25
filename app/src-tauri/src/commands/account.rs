//! The Claude account, its sign-in, and usage and quotas.

use crate::AppState;
use serde::Serialize;
use tauri::State;

#[derive(Serialize)]
pub struct UsageView {
    provider: String,
    input_tokens: u64,
    output_tokens: u64,
    cache_creation_tokens: u64,
    cache_read_tokens: u64,
    cost_usd: f64,
    runs: u64,
}

/// Which `claude` Meridian runs and whether it's signed in, as the app itself sees it.
#[tauri::command]
pub(crate) async fn claude_account() -> harness_core::account::ClaudeAccount {
    harness_core::account::claude_account().await
}

/// Sign in again: open Terminal on `claude auth login`, with the same `claude` Meridian
/// runs, so the sign-in lands where the agents will look for it.
#[tauri::command]
pub(crate) async fn claude_sign_in() -> Result<(), String> {
    let path = harness_core::account::claude_path()
        .ok_or("the Claude CLI isn't on the PATH Meridian sees")?;
    if !cfg!(target_os = "macos") {
        return Err(format!("run `{} auth login` in a terminal", path.display()));
    }
    let script = sign_in_script(&path.display().to_string());
    let out = tokio::process::Command::new("osascript")
        .args(["-e", &script])
        .output()
        .await
        .map_err(|e| format!("could not open Terminal: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// The AppleScript that opens Terminal on `<claude> auth login`: the path quoted for the
/// shell, then the whole command quoted for AppleScript.
fn sign_in_script(claude: &str) -> String {
    let shell = format!("'{}' auth login", claude.replace('\'', "'\\''"));
    format!(
        "tell application \"Terminal\"\n activate\n do script \"{}\"\nend tell",
        shell.replace('\\', "\\\\").replace('"', "\\\"")
    )
}

/// Token burn over the trailing window, summed across every open project.
///
/// Each project keeps its own database, but the limit being measured is the
/// subscription's, which is per account. Reporting one project's burn would understate
/// it by however many other projects are open — which is exactly the situation the
/// project switcher creates.
#[tauri::command]
pub(crate) async fn usage(
    state: State<'_, AppState>,
    hours: i64,
) -> Result<Vec<UsageView>, String> {
    let projects = state.projects.lock().await;
    if projects.is_empty() {
        return Err("no project is open".into());
    }

    let mut totals: std::collections::BTreeMap<String, UsageView> = Default::default();
    for session in projects.values() {
        let rows = session
            .harness
            .usage_window(hours * 3600)
            .await
            .map_err(|e| format!("{e:#}"))?;

        for row in rows {
            let entry = totals
                .entry(row.provider.clone())
                .or_insert_with(|| UsageView {
                    provider: row.provider.clone(),
                    input_tokens: 0,
                    output_tokens: 0,
                    cache_creation_tokens: 0,
                    cache_read_tokens: 0,
                    cost_usd: 0.0,
                    runs: 0,
                });
            entry.input_tokens += row.usage.input_tokens;
            entry.output_tokens += row.usage.output_tokens;
            entry.cache_creation_tokens += row.usage.cache_creation_input_tokens;
            entry.cache_read_tokens += row.usage.cache_read_input_tokens;
            entry.cost_usd += row.cost_usd;
            entry.runs += row.runs;
        }
    }

    Ok(totals.into_values().collect())
}

/// Where the tokens went over the trailing window: per role (the head agent, each worker
/// role, the side chat, the router), summed across open projects, biggest first. The
/// `provider` field carries the role.
#[tauri::command]
pub(crate) async fn usage_by_role(
    state: State<'_, AppState>,
    hours: i64,
) -> Result<Vec<UsageView>, String> {
    let projects = state.projects.lock().await;
    let mut totals: std::collections::BTreeMap<String, UsageView> = Default::default();
    for session in projects.values() {
        let rows = session
            .harness
            .usage_by_role(hours * 3600)
            .await
            .map_err(|e| format!("{e:#}"))?;
        for row in rows {
            let entry = totals
                .entry(row.provider.clone())
                .or_insert_with(|| UsageView {
                    provider: row.provider.clone(),
                    input_tokens: 0,
                    output_tokens: 0,
                    cache_creation_tokens: 0,
                    cache_read_tokens: 0,
                    cost_usd: 0.0,
                    runs: 0,
                });
            entry.input_tokens += row.usage.input_tokens;
            entry.output_tokens += row.usage.output_tokens;
            entry.cache_creation_tokens += row.usage.cache_creation_input_tokens;
            entry.cache_read_tokens += row.usage.cache_read_input_tokens;
            entry.cost_usd += row.cost_usd;
            entry.runs += row.runs;
        }
    }
    let mut rows: Vec<UsageView> = totals.into_values().collect();
    rows.sort_by_key(|r| {
        std::cmp::Reverse(r.input_tokens + r.cache_creation_tokens + r.cache_read_tokens)
    });
    Ok(rows)
}

/// Subscription headroom, as far as it is actually knowable.
///
/// Deliberately separate from `usage`: that reports what this harness has spent, which is
/// a real measurement, while this reports what the vendors say is left, which only one of
/// them tells us. Keeping them apart is what stops a token count being read as a limit.
#[tauri::command]
pub(crate) async fn quotas(state: State<'_, AppState>) -> Result<QuotaReport, String> {
    let projects = state.projects.lock().await;
    let mut limited: Vec<String> = Vec::new();
    for session in projects.values() {
        for provider in session.harness.rate_limited_providers().await {
            if !limited.contains(&provider) {
                limited.push(provider);
            }
        }
    }

    // Claude's quota is account-wide, so whichever open project heard from it last has the
    // freshest figure.
    let mut claude = None;
    for session in projects.values() {
        if let Some(snapshot) = session.harness.claude_quota_snapshot().await {
            if claude
                .as_ref()
                .is_none_or(|(seen, _): &(i64, _)| snapshot.0 > *seen)
            {
                claude = Some(snapshot);
            }
        }
    }

    // Asking Gemini's CLI can take seconds; nothing else should wait on it.
    drop(projects);
    Ok(QuotaReport {
        providers: harness_core::quota::all_quotas(claude).await,
        rate_limited: limited,
    })
}

#[derive(Serialize)]
pub struct QuotaReport {
    providers: Vec<harness_core::quota::ProviderQuota>,
    /// Providers that have hit a wall and are shedding to fallbacks right now.
    rate_limited: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sign_in_command_survives_odd_paths() {
        let script = sign_in_script("/Users/z/My \"Apps\"/it's/claude");
        assert_eq!(
            script,
            "tell application \"Terminal\"\n activate\n do script \"'/Users/z/My \\\"Apps\\\"/it'\\\\''s/claude' auth login\"\nend tell"
        );
    }
}
