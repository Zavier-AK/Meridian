//! Translating the Claude CLI's `--output-format stream-json` into harness events.
//!
//! Kept separate from process handling so it can be tested against recorded fixtures.
//! The CLI's schema is not a stable contract, so this parser is deliberately lenient:
//! anything it does not recognize yields no events rather than an error, and a
//! malformed line is reported without killing the run.

use serde_json::Value;

use crate::event::{HarnessEvent, Usage};

/// What a `result` line told us, over and above the events it produced.
#[derive(Debug, Default, Clone)]
pub struct ResultSummary {
    pub text: String,
    pub usage: Usage,
    pub cost_usd: Option<f64>,
    pub is_error: bool,
    pub backend_session_id: Option<String>,
}

#[derive(Debug, Default, Clone)]
pub struct ParsedLine {
    pub events: Vec<HarnessEvent>,
    /// Set only on the terminal `result` line.
    pub result: Option<ResultSummary>,
    /// Set on `system/init`; the id to hand `--resume` if the process dies.
    pub backend_session_id: Option<String>,
    /// Set on a `can_use_tool` request: what answering it needs.
    pub permission: Option<PendingPermission>,
    /// Set on the run's own (not a subagent's) assistant messages: everything the
    /// request that produced it read, cached or not.
    pub request_tokens: Option<u64>,
}

/// Turns the first request size seen on a stream into one [`HarnessEvent::PromptSize`].
#[derive(Debug, Default)]
pub struct PromptSizer {
    reported: bool,
}

impl PromptSizer {
    pub fn observe(&mut self, run_id: &str, parsed: &ParsedLine) -> Option<HarnessEvent> {
        let tokens = parsed.request_tokens.filter(|_| !self.reported)?;
        self.reported = true;
        Some(HarnessEvent::PromptSize {
            run_id: run_id.to_string(),
            tokens,
        })
    }
}

/// Follows how big a long-lived conversation has grown: at the end of each turn, the size
/// of that turn's last request (everything it read) as one [`HarnessEvent::ContextSize`].
/// That is what the next turn starts by reading again, so it is the number that says
/// whether the conversation has become too costly to carry on.
#[derive(Debug, Default)]
pub struct ContextTracker {
    last_request: Option<u64>,
}

impl ContextTracker {
    pub fn observe(&mut self, run_id: &str, parsed: &ParsedLine) -> Option<HarnessEvent> {
        if let Some(tokens) = parsed.request_tokens {
            self.last_request = Some(tokens);
        }
        parsed.result.as_ref()?;
        let tokens = self.last_request.take()?;
        Some(HarnessEvent::ContextSize {
            run_id: run_id.to_string(),
            tokens,
        })
    }
}

/// A permission request waiting for the person, as the CLI sent it.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingPermission {
    pub request_id: String,
    /// Echoed back unchanged on allow.
    pub input: Value,
    /// The CLI's own `addRules` suggestions, applied on "always allow".
    pub suggestions: Vec<Value>,
    /// The same, as rule strings: `Bash(git add roles.toml)`.
    pub rules: Vec<String>,
}

/// `Tool(content)`, the form `--allowedTools` takes.
fn rule_string(rule: &Value) -> Option<String> {
    let tool = rule.get("toolName").and_then(Value::as_str)?;
    Some(match rule.get("ruleContent").and_then(Value::as_str) {
        Some(content) if !content.is_empty() => format!("{tool}({content})"),
        _ => tool.to_string(),
    })
}

/// Each count on its own: one field that is null or of an unexpected shape costs that
/// field, not the whole turn's usage.
fn usage_from(value: &Value) -> Usage {
    let count = |field: &str| value.get(field).and_then(Value::as_u64).unwrap_or(0);
    Usage {
        input_tokens: count("input_tokens"),
        output_tokens: count("output_tokens"),
        cache_creation_input_tokens: count("cache_creation_input_tokens"),
        cache_read_input_tokens: count("cache_read_input_tokens"),
    }
}

/// The CLI reports tool results as either a bare string or a list of content blocks.
fn flatten_content(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| {
                item.get("text")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| item.as_str().map(str::to_string))
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Parse one line of the stream. `run_id` tags the events for UI routing.
///
/// Messages carrying a non-null `parent_tool_use_id` come from a subagent nested inside
/// this run; they are tagged with that id so the UI can nest them rather than
/// interleaving them into the parent transcript.
/// The limit windows in a `rate_limit_info` object, most familiar first.
///
/// `unifiedWindows` maps a window name to `{utilization, resetsAt}`, with utilization as a
/// fraction. Windows without a utilization are skipped rather than shown as zero — an
/// unknown share of a limit is not an empty one.
fn quota_windows(info: &Value) -> Vec<crate::quota::QuotaWindow> {
    let Some(windows) = info.get("unifiedWindows").and_then(Value::as_object) else {
        return Vec::new();
    };

    let mut out: Vec<(u8, crate::quota::QuotaWindow)> = windows
        .iter()
        .filter_map(|(name, window)| {
            let utilization = window.get("utilization").and_then(Value::as_f64)?;
            let (order, label) = match name.as_str() {
                "five_hour" => (0, "5h".to_string()),
                "seven_day" => (1, "weekly".to_string()),
                other => (2, other.replace('_', " ")),
            };
            Some((
                order,
                crate::quota::QuotaWindow {
                    label,
                    used_percent: utilization * 100.0,
                    resets_at: window.get("resetsAt").and_then(crate::quota::seconds),
                },
            ))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.label.cmp(&b.1.label)));
    out.into_iter().map(|(_, window)| window).collect()
}

/// Whether a turn failed because the CLI's sign-in did: an expired or revoked token, or a
/// refresh that was refused. Matched only on the CLI's own error shapes, so a model talking
/// about OAuth in someone's code isn't mistaken for it.
pub fn looks_like_sign_in_failure(text: &str, is_error: bool) -> bool {
    let lower = text.to_ascii_lowercase();
    let api_error = lower.starts_with("api error: 401")
        || lower.starts_with("failed to authenticate")
        || lower.contains("\"type\":\"authentication_error\"");
    let said = [
        "oauth token has expired",
        "could not be refreshed",
        "oauth token refresh failed",
        "please run /login",
        "invalid bearer token",
        "not logged in",
        "invalid api key",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    api_error || (is_error && said)
}

pub fn parse_line(run_id: &str, line: &str) -> Result<ParsedLine, String> {
    let line = line.trim();
    if line.is_empty() {
        return Ok(ParsedLine::default());
    }

    let value: Value =
        serde_json::from_str(line).map_err(|e| format!("unparseable stream line: {e}"))?;

    let mut out = ParsedLine::default();
    let msg_type = value
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();

    // Nested subagent output gets its own stream key.
    let key = value
        .get("parent_tool_use_id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| run_id.to_string());

    match msg_type {
        "system" => {
            let subtype = value
                .get("subtype")
                .and_then(Value::as_str)
                .unwrap_or_default();
            match subtype {
                "init" => {
                    let session_id = value
                        .get("session_id")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    out.backend_session_id = session_id.clone();
                    out.events.push(HarnessEvent::SessionStarted {
                        run_id: key,
                        backend_session_id: session_id,
                        // Where the CLI reports it, this distinguishes subscription OAuth
                        // (`firstParty`) from API-key billing — the whole premise, observable.
                        provider: value
                            .get("provider")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        model: value
                            .get("model")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        tools: value
                            .get("tools")
                            .and_then(Value::as_array)
                            .map(|a| {
                                a.iter()
                                    .filter_map(Value::as_str)
                                    .map(str::to_string)
                                    .collect()
                            })
                            .unwrap_or_default(),
                        mcp_servers: value
                            .get("mcp_servers")
                            .and_then(Value::as_array)
                            .map(|a| {
                                a.iter()
                                    .filter_map(|s| s.get("name").and_then(Value::as_str))
                                    .map(str::to_string)
                                    .collect()
                            })
                            .unwrap_or_default(),
                        // `pending` is still connecting, not failed; anything else that is
                        // not `connected` (failed, needs-auth) will not serve tools.
                        mcp_failed: value
                            .get("mcp_servers")
                            .and_then(Value::as_array)
                            .map(|a| {
                                a.iter()
                                    .filter(|s| {
                                        let status = s.get("status").and_then(Value::as_str);
                                        !matches!(
                                            status,
                                            Some("connected") | Some("pending") | None
                                        )
                                    })
                                    .filter_map(|s| s.get("name").and_then(Value::as_str))
                                    .map(str::to_string)
                                    .collect()
                            })
                            .unwrap_or_default(),
                    });
                }
                "api_retry" => {
                    out.events.push(HarnessEvent::ApiRetry {
                        run_id: key,
                        attempt: value.get("attempt").and_then(Value::as_u64).unwrap_or(0) as u32,
                        max_retries: value
                            .get("max_retries")
                            .and_then(Value::as_u64)
                            .unwrap_or(0) as u32,
                        retry_delay_ms: value
                            .get("retry_delay_ms")
                            .and_then(Value::as_u64)
                            .unwrap_or(0),
                        error: value
                            .get("error")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown")
                            .to_string(),
                    });
                }
                // Claude Code's own subagents. These are how a native worker is seen at all:
                // it runs inside the head agent's process, not as a process of ours.
                "task_started" => {
                    let text = |field: &str| {
                        value
                            .get(field)
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string()
                    };
                    out.events.push(HarnessEvent::SubagentStarted {
                        run_id: key,
                        task_id: text("task_id"),
                        tool_use_id: text("tool_use_id"),
                        subagent_type: text("subagent_type"),
                        description: text("description"),
                        done_when: crate::done::points_of(&text("prompt")),
                    });
                }
                "task_progress" => {
                    out.events.push(HarnessEvent::SubagentProgress {
                        run_id: key,
                        task_id: value
                            .get("task_id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .into(),
                        description: value
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .into(),
                        last_tool: value
                            .get("last_tool_name")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        total_tokens: value
                            .pointer("/usage/total_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(0),
                    });
                }
                "task_notification" => {
                    out.events.push(HarnessEvent::SubagentFinished {
                        run_id: key,
                        task_id: value
                            .get("task_id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .into(),
                        status: value
                            .get("status")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown")
                            .into(),
                        summary: value
                            .get("summary")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .into(),
                        total_tokens: value
                            .pointer("/usage/total_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(0),
                    });
                }
                // Other system subtypes (plugin_install, hook_*, permission_denied) carry no
                // state this engine acts on yet.
                _ => {}
            }
        }

        "assistant" => {
            let blocks = value
                .pointer("/message/content")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();

            for block in blocks {
                match block
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                {
                    "text" => {
                        if let Some(text) = block.get("text").and_then(Value::as_str) {
                            out.events.push(HarnessEvent::AssistantText {
                                run_id: key.clone(),
                                text: text.to_string(),
                                partial: false,
                            });
                        }
                    }
                    "thinking" => {
                        if let Some(text) = block.get("thinking").and_then(Value::as_str) {
                            out.events.push(HarnessEvent::Thinking {
                                run_id: key.clone(),
                                text: text.to_string(),
                            });
                        }
                    }
                    "tool_use" => {
                        out.events.push(HarnessEvent::ToolCall {
                            run_id: key.clone(),
                            tool_use_id: block
                                .get("id")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                            name: block
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                            input: block.get("input").cloned().unwrap_or(Value::Null),
                        });
                    }
                    _ => {}
                }
            }

            if let Some(usage) = value.pointer("/message/usage") {
                // Totals are carried on the result line and recorded there; this is only
                // for the size of the request, and only for this run's own requests.
                let usage = usage_from(usage);
                let own = value.get("parent_tool_use_id").is_none_or(Value::is_null);
                if own && usage.total_input() > 0 {
                    out.request_tokens = Some(usage.total_input());
                }
            }
        }

        "user" => {
            let blocks = value
                .pointer("/message/content")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();

            for block in blocks {
                if block.get("type").and_then(Value::as_str) == Some("tool_result") {
                    let tool_use_id = block
                        .get("tool_use_id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    // A screenshot or an opened picture comes back as image blocks
                    // beside (or instead of) text. Each becomes its own event.
                    for item in block
                        .get("content")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                    {
                        if item.get("type").and_then(Value::as_str) != Some("image") {
                            continue;
                        }
                        let source = item.get("source");
                        let base64 = source.and_then(|s| s.get("type")).and_then(Value::as_str)
                            == Some("base64");
                        if let (true, Some(data)) = (
                            base64,
                            source.and_then(|s| s.get("data")).and_then(Value::as_str),
                        ) {
                            out.events.push(HarnessEvent::ToolImage {
                                run_id: key.clone(),
                                tool_use_id: tool_use_id.clone(),
                                media_type: source
                                    .and_then(|s| s.get("media_type"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("image/png")
                                    .to_string(),
                                data: data.to_string(),
                                path: String::new(),
                            });
                        }
                    }
                    out.events.push(HarnessEvent::ToolResult {
                        run_id: key.clone(),
                        tool_use_id,
                        content: flatten_content(block.get("content").unwrap_or(&Value::Null)),
                        is_error: block
                            .get("is_error")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    });
                }
            }
        }

        // Sent once per turn. It is the only machine-readable account of Claude
        // subscription quota a `-p` process gets: `/usage` is interactive-only, and the
        // statusLine block that carries the same numbers never runs under `-p`.
        "rate_limit_event" => {
            if let Some(info) = value.get("rate_limit_info") {
                let status = info
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string();
                out.events.push(HarnessEvent::QuotaReport {
                    run_id: key,
                    provider: "claude".into(),
                    status,
                    windows: quota_windows(info),
                });
            }
        }

        "stream_event" => {
            // Token-level deltas, only present with --include-partial-messages.
            if value.pointer("/event/delta/type").and_then(Value::as_str) == Some("text_delta") {
                if let Some(text) = value.pointer("/event/delta/text").and_then(Value::as_str) {
                    out.events.push(HarnessEvent::AssistantText {
                        run_id: key,
                        text: text.to_string(),
                        partial: true,
                    });
                }
            }
        }

        "result" => {
            let is_error = value
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or_else(|| {
                    value
                        .get("subtype")
                        .and_then(Value::as_str)
                        .unwrap_or("success")
                        != "success"
                });

            let summary = ResultSummary {
                text: value
                    .get("result")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                usage: value.get("usage").map(usage_from).unwrap_or_default(),
                cost_usd: value.get("total_cost_usd").and_then(Value::as_f64),
                is_error,
                backend_session_id: value
                    .get("session_id")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            };

            out.events.push(HarnessEvent::RunFinished {
                run_id: key.clone(),
                text: summary.text.clone(),
                usage: summary.usage,
                cost_usd: summary.cost_usd,
                is_error: summary.is_error,
            });
            if looks_like_sign_in_failure(&summary.text, summary.is_error) {
                out.events.push(HarnessEvent::SignInProblem {
                    run_id: key,
                    message: summary.text.chars().take(400).collect(),
                });
            }
            out.result = Some(summary);
        }

        // The CLI asking its host whether a tool may run (`--permission-prompt-tool stdio`).
        "control_request" => {
            let request = value.get("request").cloned().unwrap_or_default();
            if request.get("subtype").and_then(Value::as_str) != Some("can_use_tool") {
                return Ok(out);
            }
            let Some(request_id) = value.get("request_id").and_then(Value::as_str) else {
                return Ok(out);
            };
            let tool = request
                .get("tool_name")
                .and_then(Value::as_str)
                .unwrap_or("a tool")
                .to_string();
            let input = request.get("input").cloned().unwrap_or(Value::Null);
            let description = request
                .get("description")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| {
                    input
                        .get("command")
                        .or_else(|| input.get("file_path"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_else(|| format!("Use {tool}"));
            let suggestions: Vec<Value> = request
                .get("permission_suggestions")
                .and_then(Value::as_array)
                .map(|all| {
                    all.iter()
                        .filter(|s| s.get("type").and_then(Value::as_str) == Some("addRules"))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            let rules: Vec<String> = suggestions
                .iter()
                .filter_map(|s| s.get("rules").and_then(Value::as_array))
                .flatten()
                .filter_map(rule_string)
                .collect();
            out.events.push(HarnessEvent::PermissionRequest {
                run_id: run_id.to_string(),
                request_id: request_id.to_string(),
                tool,
                description,
                input: input.clone(),
                rules: rules.clone(),
            });
            out.permission = Some(PendingPermission {
                request_id: request_id.to_string(),
                input,
                suggestions,
                rules,
            });
        }

        _ => {}
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_line_exposes_the_auth_provider() {
        let line = r#"{"type":"system","subtype":"init","session_id":"sess-1","model":"claude-sonnet-5",
            "provider":"firstParty","tools":["Read","Grep"],
            "mcp_servers":[{"name":"harness","status":"connected"},{"name":"github","status":"failed"},
                           {"name":"slow","status":"pending"}]}"#;

        let parsed = parse_line("run-1", line).unwrap();
        assert_eq!(parsed.backend_session_id.as_deref(), Some("sess-1"));

        match &parsed.events[0] {
            HarnessEvent::SessionStarted {
                provider,
                model,
                tools,
                mcp_servers,
                mcp_failed,
                ..
            } => {
                // The observable proof that the subscription, not an API key, is paying.
                assert_eq!(provider.as_deref(), Some("firstParty"));
                assert_eq!(model.as_deref(), Some("claude-sonnet-5"));
                assert_eq!(tools, &["Read", "Grep"]);
                assert_eq!(mcp_servers, &["harness", "github", "slow"]);
                // Only a server that will not serve tools is failed; one still connecting
                // is not.
                assert_eq!(mcp_failed, &["github"]);
            }
            other => panic!("expected SessionStarted, got {other:?}"),
        }
    }

    #[test]
    fn assistant_line_yields_text_and_tool_calls_in_order() {
        let line = r#"{"type":"assistant","parent_tool_use_id":null,"message":{"content":[
            {"type":"text","text":"Delegating."},
            {"type":"tool_use","id":"tu_1","name":"mcp__harness__delegate","input":{"role":"builder"}}
        ]}}"#;

        let parsed = parse_line("run-1", line).unwrap();
        assert_eq!(parsed.events.len(), 2);

        assert!(matches!(&parsed.events[0],
            HarnessEvent::AssistantText { text, partial: false, .. } if text == "Delegating."));

        match &parsed.events[1] {
            HarnessEvent::ToolCall {
                tool_use_id,
                name,
                input,
                run_id,
            } => {
                assert_eq!(run_id, "run-1");
                assert_eq!(tool_use_id, "tu_1");
                assert_eq!(name, "mcp__harness__delegate");
                assert_eq!(input["role"], "builder");
            }
            other => panic!("expected ToolCall, got {other:?}"),
        }
    }

    #[test]
    fn subagent_messages_are_keyed_to_their_parent_tool_call() {
        let line = r#"{"type":"assistant","parent_tool_use_id":"tu_9","message":{"content":[
            {"type":"text","text":"nested"}]}}"#;

        let parsed = parse_line("run-1", line).unwrap();
        // Not the parent run: the UI needs to nest this, not interleave it.
        assert_eq!(parsed.events[0].stream_key(), "tu_9");
    }

    #[test]
    fn images_in_a_tool_result_become_their_own_events() {
        let line = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"tu_9","content":[
            {"type":"text","text":"took it"},
            {"type":"image","source":{"type":"base64","media_type":"image/jpeg","data":"AAAA"}},
            {"type":"image","source":{"type":"url","url":"https://example.com/x.png"}}]}]}}"#;
        let parsed = parse_line("run-1", line).unwrap();
        let images: Vec<_> = parsed
            .events
            .iter()
            .filter_map(|e| match e {
                HarnessEvent::ToolImage {
                    tool_use_id,
                    media_type,
                    data,
                    ..
                } => Some((tool_use_id.as_str(), media_type.as_str(), data.as_str())),
                _ => None,
            })
            .collect();
        // Only inline images: a URL is never fetched on the agent's say-so.
        assert_eq!(images, [("tu_9", "image/jpeg", "AAAA")]);
        assert!(parsed.events.iter().any(|e| matches!(e,
            HarnessEvent::ToolResult { content, .. } if content == "took it")));
    }

    #[test]
    fn tool_results_flatten_both_string_and_block_content() {
        let as_string = r#"{"type":"user","message":{"content":[
            {"type":"tool_result","tool_use_id":"tu_1","content":"done"}]}}"#;
        let parsed = parse_line("run-1", as_string).unwrap();
        assert!(matches!(&parsed.events[0],
            HarnessEvent::ToolResult { content, is_error: false, .. } if content == "done"));

        let as_blocks = r#"{"type":"user","message":{"content":[
            {"type":"tool_result","tool_use_id":"tu_2","is_error":true,
             "content":[{"type":"text","text":"line one"},{"type":"text","text":"line two"}]}]}}"#;
        let parsed = parse_line("run-1", as_blocks).unwrap();
        assert!(matches!(&parsed.events[0],
            HarnessEvent::ToolResult { content, is_error: true, .. } if content == "line one\nline two"));
    }

    #[test]
    fn partial_text_deltas_are_marked_partial() {
        let line = r#"{"type":"stream_event","event":{"type":"content_block_delta",
            "delta":{"type":"text_delta","text":"tok"}}}"#;
        let parsed = parse_line("run-1", line).unwrap();
        assert!(matches!(&parsed.events[0],
            HarnessEvent::AssistantText { text, partial: true, .. } if text == "tok"));
    }

    #[test]
    fn rate_limit_retries_surface_for_backpressure() {
        let line = r#"{"type":"system","subtype":"api_retry","attempt":2,"max_retries":5,
            "retry_delay_ms":4000,"error":"rate_limit","session_id":"s"}"#;

        let parsed = parse_line("run-1", line).unwrap();
        match &parsed.events[0] {
            HarnessEvent::ApiRetry {
                attempt,
                max_retries,
                retry_delay_ms,
                error,
                ..
            } => {
                assert_eq!((*attempt, *max_retries, *retry_delay_ms), (2, 5, 4000));
                assert_eq!(error, "rate_limit");
            }
            other => panic!("expected ApiRetry, got {other:?}"),
        }
    }

    #[test]
    fn the_first_request_of_a_run_is_reported_once_and_subagents_are_not_it() {
        let own = |n: u64| {
            format!(
                r#"{{"type":"assistant","parent_tool_use_id":null,"message":{{"id":"m{n}","content":[],"usage":{{"input_tokens":2,"cache_creation_input_tokens":{n},"cache_read_input_tokens":6000,"output_tokens":4}}}}}}"#
            )
        };
        let nested = r#"{"type":"assistant","parent_tool_use_id":"tu_1","message":{"content":[],"usage":{"input_tokens":2,"cache_read_input_tokens":90000,"output_tokens":4}}}"#;

        assert_eq!(parse_line("w-1", nested).unwrap().request_tokens, None);

        let mut sizer = PromptSizer::default();
        let first = parse_line("w-1", &own(300)).unwrap();
        assert_eq!(first.request_tokens, Some(6302));
        assert!(matches!(
            sizer.observe("w-1", &first),
            Some(HarnessEvent::PromptSize { tokens: 6302, .. })
        ));
        // Later requests grow with the conversation; the first is the one that says
        // what the run carries before doing anything.
        let later = parse_line("w-1", &own(900)).unwrap();
        assert!(sizer.observe("w-1", &later).is_none());
    }

    #[test]
    fn result_line_captures_the_cache_floor() {
        // The "say hi" numbers from the handoff notes: a ~34k floor for 14 output tokens.
        let line = r#"{"type":"result","subtype":"success","is_error":false,"result":"hi",
            "session_id":"sess-1","total_cost_usd":0.0643,
            "usage":{"input_tokens":4,"output_tokens":14,
                     "cache_creation_input_tokens":15105,"cache_read_input_tokens":18766}}"#;

        let parsed = parse_line("run-1", line).unwrap();
        let result = parsed.result.expect("result summary");
        assert_eq!(result.text, "hi");
        assert!(!result.is_error);
        assert_eq!(result.cost_usd, Some(0.0643));
        assert_eq!(result.usage.cache_creation_input_tokens, 15_105);
        assert_eq!(result.usage.total_input(), 4 + 15_105 + 18_766);
    }

    #[test]
    fn error_results_are_flagged_from_subtype_alone() {
        let line = r#"{"type":"result","subtype":"error_max_turns","result":"","session_id":"s"}"#;
        let parsed = parse_line("run-1", line).unwrap();
        assert!(parsed.result.unwrap().is_error);
    }

    #[test]
    fn unknown_and_blank_lines_are_ignored_not_fatal() {
        assert!(parse_line("run-1", "").unwrap().events.is_empty());
        assert!(parse_line("run-1", r#"{"type":"something_new_in_2027"}"#)
            .unwrap()
            .events
            .is_empty());
        // Schema drift must not take the run down.
        assert!(parse_line("run-1", r#"{"type":"system","subtype":"init"}"#).is_ok());
    }

    #[test]
    fn malformed_json_reports_rather_than_panics() {
        assert!(parse_line("run-1", "{not json").is_err());
    }

    #[test]
    fn one_null_usage_field_does_not_zero_the_turns_usage() {
        let line = r#"{"type":"result","subtype":"success","is_error":false,"result":"ok","usage":{"input_tokens":12,"output_tokens":34,"cache_creation_input_tokens":null,"cache_read_input_tokens":5000,"server_tool_use":{"web_search_requests":0},"service_tier":"standard"},"total_cost_usd":0.01,"session_id":"s"}"#;
        let usage = parse_line("r", line).unwrap().result.unwrap().usage;
        assert_eq!(usage.input_tokens, 12);
        assert_eq!(usage.output_tokens, 34);
        assert_eq!(usage.cache_creation_input_tokens, 0);
        assert_eq!(usage.cache_read_input_tokens, 5000);
    }

    #[test]
    fn odd_lines_are_ignored_not_fatal() {
        for line in [
            r#"{"type":"assistant","message":{"content":"not a list"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use"}],"usage":"x"}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","content":{"odd":1}}]}}"#,
            r#"{"type":"rate_limit_event","rate_limit_info":{"unifiedWindows":[1,2]}}"#,
            r#"{"type":"rate_limit_event"}"#,
            r#"{"type":"control_request","request":{"subtype":"can_use_tool"}}"#,
            r#"{"type":"system"}"#,
            r#"{"type":"something_new","x":1}"#,
            r#"[1,2,3]"#,
            r#""just a string""#,
            "   ",
        ] {
            assert!(parse_line("r", line).is_ok(), "{line}");
        }
    }

    #[test]
    fn a_float_reset_time_is_kept() {
        let line = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","unifiedWindows":{"five_hour":{"utilization":0.9,"resetsAt":1790122800.0}}}}"#;
        match &parse_line("r", line).unwrap().events[..] {
            [HarnessEvent::QuotaReport { windows, .. }] => {
                assert_eq!(windows[0].resets_at, Some(1790122800));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    /// Captured verbatim from a live `claude -p --output-format stream-json` run (CLI
    /// 2.1.280); only the ids are shortened.
    #[test]
    fn reads_real_subscription_quota_from_the_rate_limit_event() {
        let line = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":1790122800,"rateLimitType":"five_hour","overageStatus":"rejected","overageDisabledReason":"out_of_credits","isUsingOverage":false,"unifiedWindows":{"seven_day":{"utilization":0.06,"resetsAt":1790668800},"five_hour":{"utilization":0.48,"resetsAt":1790122800}}},"uuid":"u","session_id":"s"}"#;
        let parsed = parse_line("orchestrator-1", line).unwrap();

        match &parsed.events[..] {
            [HarnessEvent::QuotaReport {
                provider,
                status,
                windows,
                ..
            }] => {
                assert_eq!(provider, "claude");
                assert_eq!(status, "allowed");
                // Ordered five-hour first regardless of JSON key order.
                assert_eq!(windows[0].label, "5h");
                assert!((windows[0].used_percent - 48.0).abs() < 1e-9);
                assert_eq!(windows[0].resets_at, Some(1790122800));
                assert_eq!(windows[1].label, "weekly");
                assert!((windows[1].used_percent - 6.0).abs() < 1e-9);
            }
            other => panic!("expected one quota report, got {other:?}"),
        }
    }

    #[test]
    fn a_window_without_a_utilization_is_left_out_rather_than_shown_as_zero() {
        let line = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","unifiedWindows":{"five_hour":{"resetsAt":1},"seven_day":{"utilization":0.5}}}}"#;
        let parsed = parse_line("r", line).unwrap();
        match &parsed.events[..] {
            [HarnessEvent::QuotaReport { windows, .. }] => {
                assert_eq!(windows.len(), 1);
                assert_eq!(windows[0].label, "weekly");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    /// The three lifecycle events, as captured from a live native-subagent run (CLI 2.1.280).
    #[test]
    fn reads_a_native_subagents_lifecycle() {
        let started = r#"{"type":"system","subtype":"task_started","task_id":"af7922364ce2c7f50","tool_use_id":"toolu_012b","description":"Create hello.txt file","subagent_type":"builder","is_backgrounded":false,"spawn_depth":1,"task_type":"local_agent","prompt":"Create a file\n\nDone when:\n- hello.txt exists","uuid":"u","session_id":"s"}"#;
        let progress = r#"{"type":"system","subtype":"task_progress","task_id":"af7922364ce2c7f50","tool_use_id":"toolu_012b","description":"Writing hello.txt","subagent_type":"builder","usage":{"total_tokens":3391,"tool_uses":2,"duration_ms":3365},"last_tool_name":"Write","uuid":"u","session_id":"s"}"#;
        let finished = r#"{"type":"system","subtype":"task_notification","task_id":"af7922364ce2c7f50","tool_use_id":"toolu_012b","status":"completed","output_file":"/tmp/x.output","summary":"Done. I've created the file.","usage":{"total_tokens":3682,"tool_uses":2,"duration_ms":4674},"uuid":"u","session_id":"s"}"#;

        match &parse_line("head", started).unwrap().events[..] {
            [HarnessEvent::SubagentStarted {
                task_id,
                tool_use_id,
                subagent_type,
                description,
                done_when,
                ..
            }] => {
                assert_eq!(task_id, "af7922364ce2c7f50");
                assert_eq!(tool_use_id, "toolu_012b");
                assert_eq!(subagent_type, "builder");
                assert_eq!(description, "Create hello.txt file");
                assert_eq!(done_when, &["hello.txt exists".to_string()]);
            }
            other => panic!("unexpected {other:?}"),
        }
        match &parse_line("head", progress).unwrap().events[..] {
            [HarnessEvent::SubagentProgress {
                last_tool,
                total_tokens,
                description,
                ..
            }] => {
                assert_eq!(last_tool.as_deref(), Some("Write"));
                assert_eq!(*total_tokens, 3391);
                assert_eq!(description, "Writing hello.txt");
            }
            other => panic!("unexpected {other:?}"),
        }
        match &parse_line("head", finished).unwrap().events[..] {
            [HarnessEvent::SubagentFinished {
                status,
                summary,
                total_tokens,
                ..
            }] => {
                assert_eq!(status, "completed");
                assert!(summary.starts_with("Done."));
                assert_eq!(*total_tokens, 3682);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    /// Captured from the real CLI (2.1.285) with `--permission-prompt-tool stdio`.
    #[test]
    fn a_failed_sign_in_is_recognised_and_nothing_else_is() {
        assert!(looks_like_sign_in_failure(
            "API Error: 401 {\"type\":\"error\",\"error\":{\"type\":\"authentication_error\",\"message\":\"OAuth token has expired.\"}}",
            true
        ));
        assert!(looks_like_sign_in_failure(
            "OAuth token refresh failed: the token could not be refreshed. Please run /login",
            true
        ));
        // A model discussing OAuth in the person's code is not a sign-in failure.
        assert!(!looks_like_sign_in_failure(
            "I added a check for when the OAuth token has expired and could not be refreshed.",
            false
        ));
        assert!(!looks_like_sign_in_failure("Rate limited", true));

        let line = r#"{"type":"result","subtype":"success","is_error":true,"result":"API Error: 401 OAuth token has expired","session_id":"s"}"#;
        let parsed = parse_line("r", line).unwrap();
        assert!(parsed
            .events
            .iter()
            .any(|e| matches!(e, HarnessEvent::SignInProblem { .. })));
    }

    #[test]
    fn a_permission_request_becomes_an_event_and_a_pending_answer() {
        let line = r#"{"type":"control_request","request_id":"e3bc","request":{"subtype":"can_use_tool","tool_name":"Bash","display_name":"Bash","input":{"command":"touch made-by-test.txt","description":"Create empty file made-by-test.txt"},"description":"Create empty file made-by-test.txt","permission_suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"touch made-by-test.txt"}],"behavior":"allow","destination":"localSettings"},{"type":"addDirectories","directories":["/tmp/x"],"destination":"session"},{"type":"setMode","mode":"acceptEdits","destination":"session"}],"blocked_path":"/tmp/x/made-by-test.txt","tool_use_id":"toolu_1"}}"#;
        let parsed = parse_line("head", line).unwrap();
        match &parsed.events[..] {
            [HarnessEvent::PermissionRequest {
                run_id,
                request_id,
                tool,
                description,
                rules,
                ..
            }] => {
                assert_eq!(run_id, "head");
                assert_eq!(request_id, "e3bc");
                assert_eq!(tool, "Bash");
                assert_eq!(description, "Create empty file made-by-test.txt");
                assert_eq!(rules, &["Bash(touch made-by-test.txt)".to_string()]);
            }
            other => panic!("{other:?}"),
        }
        let pending = parsed.permission.unwrap();
        assert_eq!(pending.suggestions.len(), 1, "only the addRules suggestion");
        assert_eq!(pending.input["command"], "touch made-by-test.txt");
        // An interrupt's own control_request is not a permission.
        let other = parse_line(
            "head",
            r#"{"type":"control_request","request_id":"i1","request":{"subtype":"interrupt"}}"#,
        )
        .unwrap();
        assert!(other.events.is_empty() && other.permission.is_none());
    }

    #[test]
    fn the_context_size_is_the_last_request_of_the_turn() {
        let own = |n: u64| {
            format!(
                r#"{{"type":"assistant","parent_tool_use_id":null,"message":{{"id":"m","content":[],"usage":{{"input_tokens":2,"cache_read_input_tokens":{n},"output_tokens":4}}}}}}"#
            )
        };
        let result = r#"{"type":"result","subtype":"success","result":"ok","usage":{"input_tokens":1,"output_tokens":1}}"#;
        let mut tracker = ContextTracker::default();
        for line in [own(10_000), own(30_000)] {
            assert!(tracker
                .observe("o", &parse_line("o", &line).unwrap())
                .is_none());
        }
        assert!(matches!(
            tracker.observe("o", &parse_line("o", result).unwrap()),
            Some(HarnessEvent::ContextSize { tokens: 30_002, .. })
        ));
        // A turn with no request of its own (stopped at once) says nothing.
        assert!(tracker
            .observe("o", &parse_line("o", result).unwrap())
            .is_none());
    }
}
