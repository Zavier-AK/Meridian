//! The CLI as a person runs it: the built binary, against mock roles and a scratch
//! project, with nothing reaching the network or the real home folder.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

const ROLES: &str = r#"
default_role = "builder"

[roles.builder]
provider = "mock"
isolation = "worktree"
tools = ["Read", "Write"]

[roles.reader]
provider = "mock"
isolation = "readonly"
tools = ["Read"]
"#;

/// A scratch project: a git repository with one commit and the mock fleet, and a home
/// folder of its own so nothing is read from or written to the real one.
struct Scratch {
    _dir: tempfile::TempDir,
    project: PathBuf,
    home: PathBuf,
}

impl Scratch {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        let home = dir.path().join("home");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(project.join("roles.toml"), ROLES).unwrap();
        std::fs::write(project.join("README.md"), "hello\n").unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.email", "test@example.com"],
            &["config", "user.name", "Test"],
            &["config", "commit.gpgsign", "false"],
            &["add", "-A"],
            &["commit", "-qm", "first"],
        ] {
            let out = Command::new("git")
                .args(args)
                .current_dir(&project)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}");
        }
        Self {
            _dir: dir,
            project,
            home,
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_harness-cli"));
        command
            .current_dir(&self.project)
            .env("HOME", &self.home)
            .env("XDG_DATA_HOME", self.home.join("data"))
            .env("RUST_LOG", "off")
            .env_remove("ANTHROPIC_API_KEY")
            .args(["--extensions"])
            .arg(self.home.join("extensions"));
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command().args(args).output().unwrap()
    }

    fn db(&self) -> PathBuf {
        self.home.join("harness.db")
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).to_string()
}

#[test]
fn help_names_every_command_but_the_hook() {
    let out = Command::new(env!("CARGO_BIN_EXE_harness-cli"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = stdout(&out);
    for command in [
        "roles",
        "run-worker",
        "chat",
        "mcp-serve",
        "night",
        "voice",
        "eval",
        "usage",
    ] {
        assert!(text.contains(command), "{command} missing from:\n{text}");
    }
    // Run by Claude Code, not by people.
    assert!(!text.contains("hook"), "{text}");
}

#[test]
fn roles_lists_the_fleet() {
    let scratch = Scratch::new();
    let out = scratch.run(&["roles"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    let builder = text.lines().find(|l| l.starts_with("builder")).unwrap();
    assert!(
        builder.contains("mock") && builder.contains("worktree"),
        "{text}"
    );
    assert!(
        builder.contains("can edit") && builder.contains("ready"),
        "{text}"
    );
    let reader = text.lines().find(|l| l.starts_with("reader")).unwrap();
    assert!(reader.contains("read-only"), "{text}");
}

#[test]
fn a_missing_or_broken_roles_file_is_named_in_the_error() {
    let scratch = Scratch::new();
    let out = scratch.run(&["--roles", "nope.toml", "roles"]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("loading roles from nope.toml"),
        "{}",
        stderr(&out)
    );

    std::fs::write(scratch.project.join("bad.toml"), "[roles.builder\n").unwrap();
    let out = scratch.run(&["--roles", "bad.toml", "roles"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("bad.toml"), "{}", stderr(&out));
}

#[test]
fn an_unknown_autonomy_level_lists_the_real_ones() {
    let scratch = Scratch::new();
    let out = scratch.run(&["--autonomy", "yolo", "roles"]);
    assert_eq!(out.status.code(), Some(2), "a usage error");
    let err = stderr(&out);
    for level in ["ask", "review", "land-safe", "land-most"] {
        assert!(err.contains(level), "{err}");
    }
}

#[test]
fn a_worker_runs_and_its_usage_is_kept_in_the_database() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let db = db.to_str().unwrap();

    let out = scratch.run(&["--db", db, "run-worker", "reader", "look around"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("--- result ---"), "{text}");
    assert!(
        text.contains("[reader]") && text.contains("look around"),
        "{text}"
    );

    let out = scratch.run(&["--db", db, "usage"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    let row = text
        .lines()
        .find(|l| l.starts_with("mock"))
        .unwrap_or_else(|| {
            panic!("no mock row in:\n{text}");
        });
    assert!(row.trim_end().ends_with("1 runs"), "{row}");
}

#[test]
fn a_builders_change_lands_on_its_branch_not_the_checkout() {
    let scratch = Scratch::new();
    let out = scratch.run(&[
        "run-worker",
        "builder",
        "WRITE:notes/new.txt:made by the worker",
        "--patch",
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("1 files changed"), "{text}");
    assert!(text.contains("harness/"), "{text}");
    assert!(
        text.contains("made by the worker"),
        "the diff is printed: {text}"
    );
    assert!(!scratch.project.join("notes/new.txt").exists());
}

#[test]
fn usage_with_nothing_recorded_says_so() {
    let scratch = Scratch::new();
    let out = scratch.run(&["usage", "--hours", "2"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("no usage recorded in the last 2h"));
}

#[test]
fn a_usage_window_out_of_range_is_refused_not_overflowed() {
    let scratch = Scratch::new();
    for hours in ["0", "-5", "9223372036854775807"] {
        let out = scratch.run(&["usage", "--hours", hours]);
        assert_eq!(
            out.status.code(),
            Some(2),
            "--hours {hours}: {}",
            stderr(&out)
        );
    }
}

#[test]
fn a_night_without_tasks_or_a_metric_is_refused_up_front() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let out = scratch.run(&["--db", db.to_str().unwrap(), "night", "make it faster"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("give tasks"), "{}", stderr(&out));
    // Refused before anything was set up for it.
    assert!(!db.exists());
}

#[test]
fn an_image_that_is_too_big_is_refused_before_it_is_read() {
    let scratch = Scratch::new();
    let big = scratch.home.join("big.png");
    let file = std::fs::File::create(&big).unwrap();
    file.set_len(64 * 1024 * 1024).unwrap();
    let out = scratch.run(&["chat", "hi", "--image", big.to_str().unwrap()]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("at most 5 MB"), "{}", stderr(&out));

    let out = scratch.run(&["chat", "hi", "--image", "no-such.png"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("no-such.png"), "{}", stderr(&out));
}

fn hook(scratch: &Scratch, which: &str, input: &str) -> Output {
    let mut child = scratch
        .command()
        .args(["hook", which])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn the_worktree_hooks_make_and_remove_a_harness_worktree() {
    let scratch = Scratch::new();
    let input = format!(
        r#"{{"name":"agent-a1","cwd":{}}}"#,
        serde_json::to_string(&scratch.project).unwrap()
    );
    let out = hook(&scratch, "worktree-create", &input);
    assert!(out.status.success(), "{}", stderr(&out));
    let path = PathBuf::from(stdout(&out).trim());
    assert!(path.ends_with(".harness/worktrees/agent-a1"), "{path:?}");
    assert!(path.join("README.md").is_file());

    let input = format!(
        r#"{{"worktree_path":{}}}"#,
        serde_json::to_string(&path).unwrap()
    );
    let out = hook(&scratch, "worktree-remove", &input);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!path.exists());
}

#[test]
fn the_hooks_refuse_names_and_paths_they_should_not_touch() {
    let scratch = Scratch::new();
    let climbing = format!(
        r#"{{"name":"../../outside","cwd":{}}}"#,
        serde_json::to_string(&scratch.project).unwrap()
    );
    let out = hook(&scratch, "worktree-create", &climbing);
    assert!(!out.status.success());
    assert!(!scratch.project.parent().unwrap().join("outside").exists());

    // The project itself is not a harness worktree, and is left alone.
    let input = format!(
        r#"{{"worktree_path":{}}}"#,
        serde_json::to_string(&scratch.project).unwrap()
    );
    let out = hook(&scratch, "worktree-remove", &input);
    assert!(!out.status.success());
    assert!(scratch.project.join("README.md").is_file());

    let out = hook(&scratch, "worktree-create", "not json");
    assert!(!out.status.success());
    let out = hook(&scratch, "no-such-hook", "{}");
    assert!(!out.status.success());
    assert!(stderr(&out).contains("unknown hook"), "{}", stderr(&out));
}

#[test]
fn pre_tool_use_only_answers_when_delegations_need_approval() {
    let scratch = Scratch::new();
    let input = format!(
        r#"{{"cwd":{},"tool_input":{{"subagent_type":"builder"}}}}"#,
        serde_json::to_string(&scratch.project).unwrap()
    );
    // No autonomy saved: nothing to say, and Claude Code's own flow applies.
    let out = hook(&scratch, "pre-tool-use", &input);
    assert!(out.status.success());
    assert_eq!(stdout(&out).trim(), "");
    // Garbage is no decision either, never a failure that blocks the tool.
    let out = hook(&scratch, "pre-tool-use", "{{{");
    assert!(out.status.success());
    assert_eq!(stdout(&out).trim(), "");
}

/// One HTTP/1.1 request over a fresh connection; the status code and body.
fn http(addr: &str, request: &str) -> (u16, String) {
    let mut stream = std::net::TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(20)))
        .unwrap();
    // A server may answer and hang up before reading an oversized body, so
    // a broken pipe here is an answer, not a test failure.
    let _ = stream.write_all(request.as_bytes());
    let mut response = String::new();
    let _ = stream.read_to_string(&mut response);
    let code = response
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    (code, response)
}

fn post(addr: &str, auth: Option<&str>, body: &str) -> (u16, String) {
    let auth = auth
        .map(|token| format!("Authorization: Bearer {token}\r\n"))
        .unwrap_or_default();
    http(
        addr,
        &format!(
            "POST /mcp HTTP/1.1\r\nHost: {addr}\r\n{auth}Content-Type: application/json\r\n\
             Accept: application/json, text/event-stream\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        ),
    )
}

/// Kills the server however the test ends.
struct Server(std::process::Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn mcp_serve_warns_on_stderr_when_bound_beyond_loopback() {
    let scratch = Scratch::new();
    let mut server = Server(
        scratch
            .command()
            .args(["mcp-serve", "--bind", "0.0.0.0:0"])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stderr = server.0.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines() {
            let Ok(line) = line else { break };
            if line.contains("not a loopback address") {
                let _ = tx.send(line);
                return;
            }
        }
    });
    let line = rx
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("no warning about a non-loopback bind on stderr");
    assert!(line.contains("plain HTTP"), "{line}");
}

#[test]
fn mcp_serve_refuses_strangers_and_answers_with_the_token() {
    let scratch = Scratch::new();
    let mut server = Server(
        scratch
            .command()
            .args(["mcp-serve"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut lines = BufReader::new(server.0.stdout.take().unwrap()).lines();
    let mut url = String::new();
    let mut token = String::new();
    for line in lines.by_ref() {
        let line = line.unwrap();
        if let Some(rest) = line.strip_prefix("url:") {
            url = rest.trim().to_string();
        } else if let Some(rest) = line.strip_prefix("token:") {
            token = rest.trim().to_string();
            break;
        }
    }
    let addr = url
        .strip_prefix("http://")
        .and_then(|rest| rest.strip_suffix("/mcp"))
        .unwrap_or_else(|| panic!("no url printed: {url:?}"))
        .to_string();
    assert!(addr.starts_with("127.0.0.1:"), "loopback only: {addr}");
    assert_eq!(token.len(), 48);

    let initialize = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"0"}}}"#;
    assert_eq!(post(&addr, None, initialize).0, 401);
    assert_eq!(post(&addr, Some("wrong"), initialize).0, 401);
    // A token that only starts like the real one is still wrong.
    assert_eq!(post(&addr, Some(&token[..47]), initialize).0, 401);

    let (code, body) = post(&addr, Some(&token), initialize);
    assert_eq!(code, 200, "{body}");
    assert!(body.contains("serverInfo"), "{body}");

    // Malformed JSON and a body far past any real request are refused, and the server
    // carries on answering.
    let (code, _) = post(&addr, Some(&token), "{not json");
    assert!((400..500).contains(&code), "{code}");
    let huge = format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"x","params":"{}"}}"#,
        "a".repeat(8 << 20)
    );
    let (code, _) = post(&addr, Some(&token), &huge);
    assert!(code == 0 || (400..500).contains(&code), "{code}");
    assert_eq!(post(&addr, Some(&token), initialize).0, 200);
}

#[test]
fn voice_reads_words_against_the_example_harness_offline() {
    let scratch = Scratch::new();
    let out = scratch.run(&["voice", "what's waiting for me"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        stdout(&out).contains("nothing was done"),
        "{}",
        stdout(&out)
    );

    let out = scratch.run(&["voice"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("say something"), "{}", stderr(&out));
}
