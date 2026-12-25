//! Proof on the merge card: what a change looks like, not only what its checks said.
//!
//! When a project says how to serve its app (`[verify.preview]`) and a change touches its
//! front end, the checks start the app in the checkout of exactly what would land, take a
//! screenshot of each page listed, and do the same on the branch as it is now. The card
//! shows the two side by side, so a person can see the change without running it.
//!
//! Screenshots come from the Chrome the person already has (see [`crate::screenshot`]),
//! only ever of `localhost`. Proof is evidence, not a verdict: a page that would not load
//! is reported on the card, but it does not decide the risk level.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How to serve the app for screenshots, from `[verify.preview]` in `roles.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewConfig {
    /// A command that serves the app in the foreground, e.g. `npm run dev -- --port
    /// {port}`. `{port}` is replaced with `port`.
    pub serve: String,
    #[serde(default = "default_port")]
    pub port: u16,
    /// Paths to screenshot, e.g. `["/", "/settings"]`.
    #[serde(default = "default_pages")]
    pub pages: Vec<String>,
    /// How long the app may take to answer before giving up.
    #[serde(default = "default_ready")]
    pub ready_secs: u64,
    /// Also screenshot the branch as it is now, for a before-and-after.
    #[serde(default = "yes")]
    pub before: bool,
    #[serde(default = "default_width")]
    pub width: u32,
    #[serde(default = "default_height")]
    pub height: u32,
}

fn default_port() -> u16 {
    4319
}
fn default_pages() -> Vec<String> {
    vec!["/".into()]
}
fn default_ready() -> u64 {
    90
}
fn yes() -> bool {
    true
}
fn default_width() -> u32 {
    1280
}
fn default_height() -> u32 {
    800
}

/// The most pages one change is shown on.
pub const MAX_PAGES: usize = 6;

impl PreviewConfig {
    pub fn validate(&self) -> Result<()> {
        if self.serve.trim().is_empty() {
            bail!("verify.preview.serve needs a command that serves the app");
        }
        if self.pages.is_empty() || self.pages.len() > MAX_PAGES {
            bail!("verify.preview.pages lists 1 to {MAX_PAGES} pages");
        }
        if let Some(page) = self.pages.iter().find(|p| !p.starts_with('/')) {
            bail!("verify.preview.pages are paths starting with /, not `{page}`");
        }
        if self.ready_secs == 0 {
            bail!("verify.preview.ready_secs must be above 0");
        }
        Ok(())
    }

    pub fn command(&self) -> String {
        self.serve.replace("{port}", &self.port.to_string())
    }

    pub fn url(&self, page: &str) -> String {
        format!("http://localhost:{}{page}", self.port)
    }
}

const UI_EXTENSIONS: &[&str] = &[
    "tsx", "jsx", "vue", "svelte", "astro", "html", "htm", "css", "scss", "sass", "less",
];

/// Whether a change touches what the app looks like.
pub fn touches_ui(files: &[String]) -> bool {
    files.iter().any(|path| {
        let lower = path.to_ascii_lowercase();
        lower
            .rsplit_once('.')
            .is_some_and(|(_, ext)| UI_EXTENSIONS.contains(&ext))
            || lower.starts_with("public/")
            || lower.contains("/components/")
    })
}

/// One screenshot on the card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shot {
    /// The page path, e.g. `/settings`.
    pub page: String,
    /// `before` or `after`.
    pub when: String,
    /// Where it was saved, under the project's `.harness/screenshots/`. Empty when this
    /// page could not be taken; `note` says why.
    #[serde(default)]
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// The app served from a checkout, stopped (with everything it started) when dropped.
struct Served {
    pgid: Option<u32>,
    child: tokio::process::Child,
}

impl Drop for Served {
    fn drop(&mut self) {
        // `npm run dev` starts children of its own; stopping only the shell would leave
        // the dev server holding the port. They share the process group started here.
        if let Some(pgid) = self.pgid {
            signal_group(pgid, "TERM");
        }
    }
}

/// Send `signal` to a whole process group.
///
/// Through the shell's own `kill`, never the `kill` program: Linux's (procps-ng 4.0) reads
/// `kill -TERM -1234` as process -1, which is every process the user owns.
pub fn signal_group(pgid: u32, signal: &str) {
    let _ = std::process::Command::new("sh")
        .args(["-c", &format!("kill -{signal} -{pgid}")])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

fn start(cwd: &Path, config: &PreviewConfig) -> Result<Served> {
    let mut command = tokio::process::Command::new("sh");
    command
        .arg("-c")
        .arg(config.command())
        .current_dir(cwd)
        .env("PORT", config.port.to_string())
        .env("BROWSER", "none")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let child = command
        .spawn()
        .with_context(|| format!("starting `{}`", config.command()))?;
    Ok(Served {
        pgid: child.id(),
        child,
    })
}

/// Start the app and wait until it answers. One that exits first is started again until
/// the time is up: the port can still be held for a moment by the server before it.
async fn serve(cwd: &Path, config: &PreviewConfig) -> Result<Served> {
    let mut served = start(cwd, config)?;
    let mut exited = None;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()?;
    let url = config.url(&config.pages[0]);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(config.ready_secs);
    loop {
        if client.get(&url).send().await.is_ok() {
            return Ok(served);
        }
        if let Ok(Some(status)) = served.child.try_wait() {
            exited = Some(status);
        }
        if tokio::time::Instant::now() >= deadline {
            bail!(
                "`{}` didn't answer on port {} within {}s{}",
                config.command(),
                config.port,
                config.ready_secs,
                exited.map_or(String::new(), |status| format!(" (it stopped: {status})"))
            );
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
        if matches!(served.child.try_wait(), Ok(Some(_))) {
            served = start(cwd, config)?;
        }
    }
}

/// Serve the app from `cwd` and screenshot each page, saving into the project's
/// screenshots folder. One page that fails doesn't stop the others.
pub async fn shoot(
    cwd: &Path,
    project_root: &Path,
    config: &PreviewConfig,
    when: &str,
) -> Result<Vec<Shot>> {
    let _served = serve(cwd, config).await?;
    let mut shots = Vec::new();
    for page in &config.pages {
        let shot = match crate::screenshot::capture(&config.url(page), config.width, config.height)
            .await
            .and_then(|png| save(project_root, &png))
        {
            Ok(path) => Shot {
                page: page.clone(),
                when: when.into(),
                path: path.display().to_string(),
                note: None,
            },
            Err(err) => Shot {
                page: page.clone(),
                when: when.into(),
                path: String::new(),
                note: Some(format!("{err:#}")),
            },
        };
        shots.push(shot);
    }
    Ok(shots)
}

fn save(project_root: &Path, png: &[u8]) -> Result<PathBuf> {
    use base64::Engine;
    crate::attachments::save_shot(
        project_root,
        &base64::engine::general_purpose::STANDARD.encode(png),
    )
}

/// One line for the card.
pub fn summary(shots: &[Shot]) -> String {
    let taken = shots.iter().filter(|s| !s.path.is_empty()).count();
    let pages = shots
        .iter()
        .map(|s| s.page.as_str())
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    let both = shots.iter().any(|s| s.when == "before");
    let mut line = format!(
        "{pages} page{} {}",
        if pages == 1 { "" } else { "s" },
        if both { "before and after" } else { "after" }
    );
    if taken < shots.len() {
        line.push_str(&format!("; {} couldn't be taken", shots.len() - taken));
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn front_end_files_count_as_ui_and_engine_files_do_not() {
        let files = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(touches_ui(&files(&["app/src/Inbox.tsx"])));
        assert!(touches_ui(&files(&["app/src/styles.css"])));
        assert!(touches_ui(&files(&["web/src/components/Button.ts"])));
        assert!(!touches_ui(&files(&[
            "crates/core/src/lib.rs",
            "README.md"
        ])));
    }

    #[test]
    fn the_preview_config_needs_a_command_and_real_paths() {
        let config: PreviewConfig =
            toml::from_str("serve = \"npm run dev -- --port {port}\"").unwrap();
        assert!(config.validate().is_ok());
        assert_eq!(config.command(), "npm run dev -- --port 4319");
        assert_eq!(config.url("/"), "http://localhost:4319/");
        let bad = PreviewConfig {
            pages: vec!["settings".into()],
            ..config.clone()
        };
        assert!(bad.validate().is_err());
        let empty = PreviewConfig {
            serve: " ".into(),
            ..config
        };
        assert!(empty.validate().is_err());
    }

    #[tokio::test]
    async fn a_server_that_stops_before_it_answers_is_started_again() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("serve.py"),
            "import http.server, socketserver, sys\n\
             socketserver.TCPServer.allow_reuse_address = True\n\
             socketserver.TCPServer(('127.0.0.1', int(sys.argv[1])), http.server.SimpleHTTPRequestHandler).serve_forever()\n",
        )
        .unwrap();
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let config = |serve: &str, ready_secs: u64| PreviewConfig {
            port,
            ready_secs,
            ..toml::from_str(&format!("serve = \"{serve}\"")).unwrap()
        };
        // Fails the first time, as when the port is still held.
        let second_try =
            "if [ -f tried ]; then exec python3 serve.py {port}; else touch tried; exit 1; fi";
        assert!(serve(dir.path(), &config(second_try, 20)).await.is_ok());

        let error = serve(dir.path(), &config("exit 3", 1)).await.err().unwrap();
        assert!(format!("{error:#}").contains("it stopped"), "{error:#}");
    }

    #[test]
    fn the_summary_says_how_many_pages_and_what_failed() {
        let shot = |page: &str, when: &str, ok: bool| Shot {
            page: page.into(),
            when: when.into(),
            path: if ok { "x.png".into() } else { String::new() },
            note: None,
        };
        assert_eq!(
            summary(&[shot("/", "before", true), shot("/", "after", true)]),
            "1 page before and after"
        );
        assert_eq!(
            summary(&[shot("/", "after", true), shot("/a", "after", false)]),
            "2 pages after; 1 couldn't be taken"
        );
    }
}
