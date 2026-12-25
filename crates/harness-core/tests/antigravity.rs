//! The Antigravity backend against a stand-in `agy` that behaves as Google's does (1.6.4).
//!
//! One test, because it sets the process's `PATH` and `HOME`.
#![cfg(unix)]

use harness_core::agents::{run_worker, WorkerSpec};
use harness_core::roles::RoleRegistry;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

const AGY: &str = r#"#!/bin/sh
case "$1" in
login) [ -f "$HOME/signed-out" ] || exit 0
  echo "Error: not signed in; run 'agy login' to sign in" >&2; exit 1;;
models) echo "gemini-4-argon   Gemini 4 Argon"; echo "claude-opus-5-5  Claude"; exit 0;;
usage) echo '{"command":{"name":"usage","data":{"groups":[
  {"name":"Gemini Models","buckets":[
    {"id":"gemini-weekly","window":"weekly","remaining_fraction":0.9},
    {"id":"gemini-5h","window":"5h","remaining_fraction":0.25,"reset_time":"2030-01-01T00:00:00Z"}]},
  {"name":"Claude and GPT models","buckets":[{"id":"3p-weekly","window":"weekly","remaining_fraction":1}]}]}}}'
  exit 0;;
esac
[ -n "$GEMINI_API_KEY" ] && { echo "would bill the API key" >&2; exit 1; }
for last; do :; done
echo "$last" > written.txt
echo '{"event":"init","conversation_id":"c1","init":{"cwd":"."}}'
echo '{"event":"result","result":{"status":"SUCCESS","response":"Wrote it.","usage":{"input_tokens":10,"output_tokens":3}}}'
"#;

fn spec(cwd: &Path) -> WorkerSpec {
    let registry = RoleRegistry::from_toml(
        "[roles.gemini]\nprovider = \"antigravity\"\nmodel = \"gemini-4-argon\"\n",
    )
    .unwrap();
    WorkerSpec {
        run_id: "r".into(),
        role_name: "gemini".into(),
        role: registry.roles["gemini"].clone(),
        task: "write the file".into(),
        cwd: cwd.to_path_buf(),
        context_files: vec![],
        extras: Default::default(),
        resume_session_id: None,
    }
}

#[tokio::test]
async fn a_gemini_worker_runs_through_the_cli_and_its_limits_are_read() {
    let dir = tempfile::tempdir().unwrap();
    let (bin, home, project) = (
        dir.path().join("bin"),
        dir.path().join("home"),
        dir.path().join("project"),
    );
    for folder in [&bin, &home, &project.join(".git")] {
        std::fs::create_dir_all(folder).unwrap();
    }
    std::fs::write(bin.join("agy"), AGY).unwrap();
    std::fs::set_permissions(bin.join("agy"), PermissionsExt::from_mode(0o755)).unwrap();
    let path = std::env::var("PATH").unwrap_or_default();
    std::env::set_var("PATH", format!("{}:{path}", bin.display()));
    std::env::set_var("HOME", &home);
    std::env::set_var("GEMINI_API_KEY", "a key that must not be used");
    let (sink, _events) = tokio::sync::mpsc::unbounded_channel();

    let outcome = run_worker(&spec(&project), &sink).await.unwrap();
    assert!(!outcome.is_error, "{}", outcome.text);
    assert_eq!(outcome.text, "Wrote it.");
    assert_eq!(outcome.usage.input_tokens, 10);
    assert_eq!(outcome.backend_session_id.as_deref(), Some("c1"));
    let prompt = std::fs::read_to_string(project.join("written.txt")).unwrap();
    assert_eq!(prompt.trim(), "write the file");

    // The Gemini windows only, short one first.
    let quota = harness_core::quota::antigravity_quota().await;
    let windows: Vec<_> = quota
        .windows
        .iter()
        .map(|w| (w.label.as_str(), w.used_percent.round(), w.resets_at))
        .collect();
    assert_eq!(
        windows,
        [("5h", 75.0, Some(1_893_456_000)), ("weekly", 10.0, None)]
    );
    assert_eq!(
        harness_core::agents::antigravity::models().await,
        ["gemini-4-argon"]
    );

    // Not signed in: the card has to say what to do about it.
    std::fs::write(home.join("signed-out"), "").unwrap();
    let refused = run_worker(&spec(&project), &sink)
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("agy login"), "{refused}");
    std::fs::remove_file(home.join("signed-out")).unwrap();

    // A repository with hooks of its own is refused, before anything starts.
    std::fs::remove_file(project.join("written.txt")).unwrap();
    std::fs::create_dir_all(project.join(".agents")).unwrap();
    std::fs::write(project.join(".agents/hooks.json"), "{}").unwrap();
    let mut spec = spec(&project);
    let refused = run_worker(&spec, &sink).await.unwrap_err().to_string();
    assert!(refused.contains(".agents/hooks.json"), "{refused}");
    assert!(!project.join("written.txt").exists());
    spec.role
        .provider_opts
        .insert("allow_repo_hooks".into(), "true".into());
    assert!(!run_worker(&spec, &sink).await.unwrap().is_error);
}
