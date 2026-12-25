//! Gemini on a Google AI plan, through Google's Antigravity CLI (`agy`).
//!
//! Google's Gemini CLI stopped serving AI Pro and Ultra plans in June 2026; `agy` is what
//! they cover now. Its terms allow another harness to run the *unmodified* CLI headless
//! under the person's own sign-in, and forbid using its credentials anywhere else. So
//! this only ever starts the binary and reads what it prints: it never touches a token.
//!
//! What a worker may do is set per run with `--settings`, which is never saved, so the
//! person's own Antigravity set-up is left as it is.

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

use super::{compose_prompt, scrub_api_keys, EventSink, RunOutcome, WorkerSpec};
use crate::event::{HarnessEvent, Usage};
use crate::roles::{Isolation, Role};

pub const BINARY: &str = "agy";

/// `provider_opts.allow_repo_hooks = "true"` lets a role run in a repository that brings
/// its own Antigravity hooks, servers or plugins (see [`repo_automation`]).
const ALLOW_REPO_HOOKS: &str = "allow_repo_hooks";

/// Files in a repository that make `agy` start programs of the repository's choosing.
const AUTOMATION: &[&str] = &[
    ".agents/hooks.json",
    ".agents/mcp_config.json",
    ".agents/plugins.json",
    ".agents/plugins",
];

/// Whether this is a Gemini model's id, as `agy models` lists them.
///
/// Antigravity also serves other vendors' models, on a separate limit. Roles are kept to
/// Gemini so that the usage figure, and "another vendor reviews", mean what they say.
pub fn is_gemini(model: &str) -> bool {
    model.starts_with("gemini-")
        && model
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'))
}

/// Take everything out of the environment that would bill an API instead of the plan.
pub fn scrub(cmd: &mut Command) {
    scrub_api_keys(cmd);
    for key in ["GEMINI_API_KEY", "GOOGLE_API_KEY", "AGY_ADC_AUTH"] {
        cmd.env_remove(key);
    }
}

/// The first file in the checkout that would have `agy` run the repository's own commands.
///
/// Headless `agy` has been reported to run a workspace's hooks without asking, outside its
/// sandbox (google-antigravity/antigravity-cli#1400). A worker may be started on code
/// nobody here has read, so that is refused rather than risked. Looks from `cwd` up to the
/// repository's root, since a project can be a folder inside one.
fn repo_automation(cwd: &Path) -> Option<PathBuf> {
    for dir in cwd.ancestors() {
        if let Some(found) = AUTOMATION.iter().map(|f| dir.join(f)).find(|p| p.exists()) {
            return Some(found);
        }
        if dir.join(".git").exists() {
            break;
        }
    }
    None
}

/// Where a linked worktree's git data really is. It lies outside the worktree, so without
/// a grant `git status` and `git diff` fail there.
fn shared_git_dir(cwd: &Path) -> Option<PathBuf> {
    let pointer = std::fs::read_to_string(cwd.join(".git")).ok()?;
    let own = cwd.join(pointer.trim().strip_prefix("gitdir:")?.trim());
    let common = match std::fs::read_to_string(own.join("commondir")) {
        Ok(relative) => own.join(relative.trim()),
        Err(_) => own,
    };
    common.canonicalize().ok()
}

/// The person's own Antigravity permission rules, which ours are added to: `--settings`
/// replaces the whole key, and a run must not lose something they denied.
fn own_permissions() -> Value {
    std::env::var_os("HOME")
        .map(|home| Path::new(&home).join(".gemini/antigravity-cli/settings.json"))
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|settings| settings.get("permissions").cloned())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
}

fn add_rule(permissions: &mut Value, list: &str, rule: String) {
    if !permissions[list].is_array() {
        permissions[list] = json!([]);
    }
    if let Some(rules) = permissions[list].as_array_mut() {
        rules.push(json!(rule));
    }
}

/// Settings for one run. Commands run without asking but inside the CLI's sandbox (no
/// network, no writes outside the checkout), a readonly role can't write files at all, and
/// paid credits stay off however the person's own Antigravity is set.
fn settings(isolation: Isolation, git_dir: Option<&Path>, mut permissions: Value) -> Value {
    if let Some(dir) = git_dir {
        add_rule(
            &mut permissions,
            "allow",
            format!("read_file({})", dir.display()),
        );
    }
    if matches!(isolation, Isolation::Readonly | Isolation::None) {
        add_rule(&mut permissions, "deny", "write_file(*)".into());
    }
    json!({
        "toolPermission": "proceed-in-sandbox",
        "enableTerminalSandbox": true,
        "allowNonWorkspaceAccess": false,
        "useG1Credits": false,
        "permissions": permissions,
    })
}

fn build_args(role: &Role, settings: &Value, prompt: &str) -> Vec<String> {
    let mut args: Vec<String> = [
        "--output-format",
        "stream-json",
        // Its own process: work handed to the CLI's shared server would carry on after the
        // person stops the worker, which kills only what was started here.
        "--no-server",
        // A task that begins with `/` is a task, not a command.
        "--disable-slash-commands",
        "--sandbox",
        // Not `auto`, the CLI's default: it may write into other repositories unasked.
        "--mode",
        "accept-edits",
        "--settings",
    ]
    .map(String::from)
    .to_vec();
    args.push(settings.to_string());
    if let Some(model) = &role.model {
        args.push("--model".into());
        args.push(model.clone());
    }
    if let Some(effort) = role.provider_opts.get("effort") {
        args.push("--effort".into());
        args.push(effort.clone());
    }
    args.push("-p".into());
    args.push(super::positional(prompt));
    args
}

/// Usage as `agy` counts it: cached tokens are apart from `input_tokens`, and thinking is
/// already inside `output_tokens`.
fn usage(body: &Value) -> Usage {
    let count = |field: &str| body.get(field).and_then(Value::as_u64).unwrap_or(0);
    Usage {
        input_tokens: count("input_tokens"),
        output_tokens: count("output_tokens"),
        cache_read_input_tokens: count("cache_read_tokens"),
        ..Default::default()
    }
}

fn string(value: &Value, field: &str) -> String {
    match value.get(field) {
        Some(Value::String(text)) => text.clone(),
        None | Some(Value::Null) => String::new(),
        Some(other) => other.to_string(),
    }
}

/// Reads `agy -p --output-format stream-json`, one JSON object per line.
#[derive(Default)]
struct Stream {
    run_id: String,
    model: Option<String>,
    /// The message being streamed, kept to send whole once its step is done.
    message: String,
    /// Tool steps already announced, so a step reported twice is one call.
    announced: std::collections::HashSet<String>,
    /// Whether the closing `result` line arrived, without which the run didn't finish.
    finished: bool,
}

impl Stream {
    fn read(&mut self, line: &str) -> Result<Vec<HarnessEvent>, String> {
        let line = line.trim();
        if line.is_empty() {
            return Ok(Vec::new());
        }
        let value: Value =
            serde_json::from_str(line).map_err(|e| format!("unparseable agy line: {e}"))?;
        let kind = string(&value, "event");
        let body = value.get(&kind).unwrap_or(&Value::Null);
        Ok(match kind.as_str() {
            "init" => vec![HarnessEvent::SessionStarted {
                run_id: self.run_id.clone(),
                backend_session_id: value
                    .get("conversation_id")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                provider: Some("antigravity".into()),
                model: body
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| self.model.clone()),
                tools: Vec::new(),
                mcp_servers: Vec::new(),
                mcp_failed: Vec::new(),
            }],
            "step_update" => self.step(body),
            "result" => self.result(body),
            _ => Vec::new(),
        })
    }

    fn step(&mut self, step: &Value) -> Vec<HarnessEvent> {
        let run_id = self.run_id.clone();
        let done = string(step, "state") == "DONE";
        let mut events = Vec::new();
        match string(step, "step_type").as_str() {
            "agent_response" => {
                let delta = string(step, "text_delta");
                if !delta.is_empty() {
                    self.message.push_str(&delta);
                    events.push(HarnessEvent::AssistantText {
                        run_id: run_id.clone(),
                        text: delta,
                        partial: true,
                    });
                }
                if done {
                    let text = std::mem::take(&mut self.message);
                    if !text.trim().is_empty() {
                        events.push(HarnessEvent::AssistantText {
                            run_id,
                            text: text.trim_end().to_string(),
                            partial: false,
                        });
                    }
                }
            }
            "tool" => {
                let id = format!("step-{}", string(step, "step_index"));
                let info = step.get("tool_info").unwrap_or(&Value::Null);
                let parameters = info
                    .get("parameters")
                    .filter(|p| p.as_object().is_some_and(|p| !p.is_empty()));
                // Announced once its parameters are known: several calls without any
                // would look like one call repeated, which is how a loop is recognised.
                if (parameters.is_some() || done) && self.announced.insert(id.clone()) {
                    let tool = string(step, "tool_name");
                    let (name, input) = match parameters.and_then(|p| p.get("CommandLine")) {
                        Some(command) => ("Bash".into(), json!({ "command": command })),
                        None => (tool, parameters.cloned().unwrap_or_else(|| json!({}))),
                    };
                    events.push(HarnessEvent::ToolCall {
                        run_id: run_id.clone(),
                        tool_use_id: id.clone(),
                        name,
                        input,
                    });
                }
                if done {
                    let error = info.get("error").filter(|e| !e.is_null());
                    events.push(HarnessEvent::ToolResult {
                        run_id,
                        tool_use_id: id,
                        content: match error {
                            Some(error) if error.get("message").is_some() => {
                                string(error, "message")
                            }
                            Some(error) => error.to_string(),
                            None => string(info, "output"),
                        },
                        is_error: error.is_some(),
                    });
                }
            }
            _ => {}
        }
        events
    }

    fn result(&mut self, result: &Value) -> Vec<HarnessEvent> {
        self.finished = true;
        let run_id = self.run_id.clone();
        let failed = string(result, "status") != "SUCCESS";
        let mut events = vec![HarnessEvent::RunFinished {
            run_id: run_id.clone(),
            text: string(result, "response"),
            usage: result.get("usage").map(usage).unwrap_or_default(),
            // Covered by the plan; no dollar figure is reported or meaningful.
            cost_usd: None,
            is_error: failed,
        }];
        if failed {
            let message = match string(result, "error") {
                error if error.is_empty() => {
                    format!("Antigravity ended the run as {}", string(result, "status"))
                }
                error => error,
            };
            events.push(HarnessEvent::Error { run_id, message });
        }
        events
    }
}

pub async fn run(spec: &WorkerSpec, sink: &EventSink) -> Result<RunOutcome> {
    let allowed = spec
        .role
        .provider_opts
        .get(ALLOW_REPO_HOOKS)
        .is_some_and(|v| v == "true");
    if let Some(found) = repo_automation(&spec.cwd).filter(|_| !allowed) {
        bail!(
            "Gemini was not started: this repository contains `{}`, and Antigravity can run \
             what it names without asking. If you trust it, set provider_opts = {{ \
             {ALLOW_REPO_HOOKS} = \"true\" }} on the `{}` role in roles.toml.",
            found.strip_prefix(&spec.cwd).unwrap_or(&found).display(),
            spec.role_name
        );
    }

    if signed_out().await {
        bail!("Antigravity isn't signed in — run `agy login` in Terminal, then try again");
    }

    let settings = settings(
        spec.role.isolation,
        shared_git_dir(&spec.cwd).as_deref(),
        own_permissions(),
    );
    let mut cmd = Command::new(BINARY);
    cmd.args(build_args(&spec.role, &settings, &compose_prompt(spec)))
        .current_dir(&spec.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    scrub(&mut cmd);

    let mut child = cmd
        .spawn()
        .context("spawning `agy` — is the Antigravity CLI installed and on PATH?")?;

    // Its last words matter: a bad option is explained here, not on stdout.
    let stderr = child.stderr.take().context("agy child has no stderr")?;
    let run_id = spec.run_id.clone();
    let complaints = tokio::spawn(async move {
        let mut last = String::new();
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            tracing::warn!(run_id = %run_id, "agy stderr: {line}");
            if !line.trim().is_empty() {
                last = line;
            }
        }
        last
    });

    let stdout = child.stdout.take().context("agy child has no stdout")?;
    let mut lines = BufReader::new(stdout).lines();
    let mut stream = Stream {
        run_id: spec.run_id.clone(),
        model: spec.role.model.clone(),
        ..Default::default()
    };
    let mut outcome = RunOutcome::default();
    let mut last_message = String::new();

    while let Some(line) = lines.next_line().await? {
        let events = match stream.read(&line) {
            Ok(events) => events,
            Err(err) => {
                tracing::warn!(run_id = %spec.run_id, "{err}");
                continue;
            }
        };
        for event in events {
            match &event {
                HarnessEvent::AssistantText {
                    text,
                    partial: false,
                    ..
                } => last_message = text.clone(),
                HarnessEvent::SessionStarted {
                    backend_session_id, ..
                } => outcome.backend_session_id = backend_session_id.clone(),
                HarnessEvent::RunFinished { usage, text, .. } => {
                    outcome.usage.add(usage);
                    if !text.trim().is_empty() {
                        last_message = text.clone();
                    }
                }
                HarnessEvent::Error { message, .. } => {
                    outcome.is_error = true;
                    last_message = message.clone();
                }
                _ => {}
            }
            let _ = sink.send(event);
        }
    }

    let status = child.wait().await?;
    if !status.success() || !stream.finished {
        // An error already read from the stream says more than the exit code does.
        if !outcome.is_error {
            let said = complaints.await.unwrap_or_default();
            last_message = if said.is_empty() {
                format!("agy ended without a result ({status})")
            } else {
                format!("agy: {said}")
            };
        }
        outcome.is_error = true;
    }

    outcome.text = last_message;
    Ok(outcome)
}

/// Whether the CLI says nobody is signed in. Asked before a run, since a signed-out run
/// opens a browser and waits a minute for it. Any other answer lets the run go ahead.
async fn signed_out() -> bool {
    let mut cmd = Command::new(BINARY);
    cmd.args(["login", "--status"])
        .stdin(Stdio::null())
        .kill_on_drop(true);
    scrub(&mut cmd);
    match tokio::time::timeout(std::time::Duration::from_secs(15), cmd.output()).await {
        Ok(Ok(output)) => {
            !output.status.success()
                && String::from_utf8_lossy(&output.stderr).contains("not signed in")
        }
        _ => false,
    }
}

/// The Gemini models this account can use, as `agy models` lists them. Empty when it
/// can't say (not signed in, for one).
pub async fn models() -> Vec<String> {
    let Some(text) = output(&["models"]).await else {
        return Vec::new();
    };
    models_in(&text)
}

/// The listing's layout isn't documented, so this looks for ids wherever they stand.
fn models_in(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for word in text.split(|c: char| c.is_whitespace() || matches!(c, '"' | ',' | '(' | ')')) {
        if is_gemini(word) && !found.iter().any(|m| m == word) {
            found.push(word.to_string());
        }
    }
    found
}

/// What a short, free `agy` subcommand prints, or `None` if it fails or hangs.
pub(crate) async fn output(args: &[&str]) -> Option<String> {
    let mut cmd = Command::new(BINARY);
    cmd.args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    scrub(&mut cmd);
    let output = tokio::time::timeout(std::time::Duration::from_secs(15), cmd.output())
        .await
        .ok()?
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roles::Provider;

    fn role(isolation: Isolation) -> Role {
        Role {
            provider: Provider::Antigravity,
            model: Some("gemini-4-argon-high".into()),
            isolation,
            tools: vec![],
            brief: None,
            permission_mode: None,
            base_url: None,
            provider_opts: Default::default(),
            fallback_role: None,
            max_turns: None,
        }
    }

    fn read_all(lines: &[&str]) -> Vec<HarnessEvent> {
        let mut stream = Stream {
            run_id: "r".into(),
            ..Default::default()
        };
        lines
            .iter()
            .flat_map(|line| stream.read(line).unwrap())
            .collect()
    }

    #[test]
    fn a_worker_is_sandboxed_and_never_spends_credits() {
        let settings = settings(Isolation::Worktree, None, json!({}));
        let args = build_args(&role(Isolation::Worktree), &settings, "- do this");
        assert!(args.contains(&"--sandbox".to_string()));
        assert!(!args.iter().any(|a| a.contains("dangerously")));
        assert_eq!(settings["useG1Credits"], false);
        assert_eq!(settings["toolPermission"], "proceed-in-sandbox");
        assert!(settings["permissions"].get("deny").is_none());
        let model = args.iter().position(|a| a == "--model").unwrap();
        assert_eq!(args[model + 1], "gemini-4-argon-high");
        assert!(args.contains(&"--no-server".to_string()));
        assert!(args.contains(&"--disable-slash-commands".to_string()));
        // The prompt is `-p`'s value and can't be read as a flag.
        assert_eq!(args[args.len() - 2..], ["-p", "\n- do this"]);
    }

    #[test]
    fn a_reviewer_cannot_write_and_the_persons_own_rules_are_kept() {
        let own = json!({ "deny": ["command(rm)"], "ask": ["command(git push)"] });
        let settings = settings(Isolation::Readonly, Some(Path::new("/repo/.git")), own);
        assert_eq!(
            settings["permissions"],
            json!({
                "deny": ["command(rm)", "write_file(*)"],
                "ask": ["command(git push)"],
                "allow": ["read_file(/repo/.git)"],
            })
        );
    }

    #[test]
    fn a_repository_that_brings_its_own_hooks_is_spotted_from_a_subfolder() {
        let repo = tempfile::tempdir().unwrap();
        let app = repo.path().join("app");
        std::fs::create_dir_all(repo.path().join(".git")).unwrap();
        std::fs::create_dir_all(repo.path().join(".agents/skills")).unwrap();
        std::fs::create_dir_all(&app).unwrap();
        assert_eq!(repo_automation(&app), None, "skills alone run nothing");

        let hooks = repo.path().join(".agents/hooks.json");
        std::fs::write(&hooks, "{}").unwrap();
        assert_eq!(repo_automation(&app), Some(hooks));

        // Another repository inside this one answers only for itself.
        std::fs::create_dir_all(app.join(".git")).unwrap();
        assert_eq!(repo_automation(&app), None);
    }

    #[test]
    fn a_linked_worktrees_git_data_is_found() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let own = root.join("repo/.git/worktrees/w");
        let tree = root.join("w");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::write(own.join("commondir"), "../..\n").unwrap();
        std::fs::write(tree.join(".git"), format!("gitdir: {}\n", own.display())).unwrap();
        assert_eq!(shared_git_dir(&tree), Some(root.join("repo/.git")));
        assert_eq!(shared_git_dir(&root.join("repo")), None);
    }

    #[test]
    fn a_run_reads_as_messages_tools_and_a_result() {
        let events = read_all(&[
            r#"{"event":"init","conversation_id":"c1","init":{"cwd":"/p","tools":["run_command"],"permission_mode":"accept-edits"}}"#,
            r#"{"event":"step_update","step_update":{"step_index":1,"state":"ACTIVE","step_type":"tool","tool_name":"run_command"}}"#,
            r#"{"event":"step_update","step_update":{"step_index":1,"state":"DONE","step_type":"tool","tool_name":"run_command","tool_info":{"name":"run_command","parameters":{"CommandLine":"cargo test"},"output":"ok"}}}"#,
            r#"{"event":"step_update","step_update":{"step_index":2,"state":"DONE","step_type":"tool","tool_name":"write_to_file","tool_info":{"parameters":{"Path":"a"},"error":{"type":"denied","message":"not allowed"}}}}"#,
            r#"{"event":"step_update","step_update":{"step_index":3,"state":"ACTIVE","step_type":"agent_response","text_delta":"All "}}"#,
            r#"{"event":"step_update","step_update":{"step_index":3,"state":"DONE","step_type":"agent_response","text_delta":"done.\n"}}"#,
            r#"{"event":"result","result":{"conversation_id":"c1","status":"SUCCESS","response":"All done.","usage":{"input_tokens":278,"output_tokens":4,"thinking_tokens":2,"cache_read_tokens":30214,"total_tokens":282}}}"#,
        ]);
        assert!(
            matches!(&events[0], HarnessEvent::SessionStarted { backend_session_id: Some(id), .. } if id == "c1")
        );
        assert!(
            matches!(&events[1], HarnessEvent::ToolCall { name, input, .. } if name == "Bash" && input["command"] == "cargo test")
        );
        assert!(
            matches!(&events[2], HarnessEvent::ToolResult { content, is_error: false, .. } if content == "ok")
        );
        assert!(
            matches!(&events[3], HarnessEvent::ToolCall { name, .. } if name == "write_to_file")
        );
        assert!(
            matches!(&events[4], HarnessEvent::ToolResult { content, is_error: true, .. } if content == "not allowed")
        );
        assert!(
            matches!(&events[7], HarnessEvent::AssistantText { text, partial: false, .. } if text == "All done.")
        );
        let HarnessEvent::RunFinished {
            usage,
            is_error: false,
            ..
        } = &events[8]
        else {
            panic!("expected a finished run, got {:?}", events[8]);
        };
        assert_eq!(
            (
                usage.input_tokens,
                usage.output_tokens,
                usage.cache_read_input_tokens
            ),
            (278, 4, 30214)
        );
        assert_eq!(events.len(), 9);
    }

    #[test]
    fn a_failed_run_says_why() {
        let events = read_all(&[
            r#"{"event":"result","result":{"status":"ERROR","response":"","error":"5-hour usage limit reached"}}"#,
        ]);
        assert!(
            matches!(&events[1], HarnessEvent::Error { message, .. } if message == "5-hour usage limit reached")
        );
    }

    #[test]
    fn only_gemini_models_are_offered() {
        let listing = "gemini-4-argon-high  Gemini 4 Argon (High)\nclaude-opus-5-5\n\
                       {\"id\":\"gemini-3.5-flash\"}\ngemini-4-argon-high\n";
        assert_eq!(
            models_in(listing),
            ["gemini-4-argon-high", "gemini-3.5-flash"]
        );
    }
}
