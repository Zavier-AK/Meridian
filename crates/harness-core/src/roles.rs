//! The fleet: which backend runs a role, and how much of the filesystem it may touch.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// Which CLI or endpoint backs a role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    /// The `claude` CLI, subscription OAuth.
    Claude,
    /// The `codex` CLI. Also the way local models get a real agent loop, via
    /// `model_provider = "ollama" | "lmstudio"`.
    Codex,
    /// Raw OpenAI-compatible chat completions. No agent loop, no tools, near-zero latency.
    OpenaiCompat,
    /// The `claude` CLI pointed at OpenRouter: any model it serves, with Claude Code's
    /// agent loop. Billed per token to the OpenRouter key, not a subscription.
    Openrouter,
    /// Deterministic stand-in so the orchestration loop is testable without a network.
    Mock,
}

impl Provider {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::OpenaiCompat => "openai_compat",
            Self::Openrouter => "openrouter",
            Self::Mock => "mock",
        }
    }

    /// Whether workers run as the `claude` CLI, and so take its flags and can be resumed.
    pub fn runs_claude_cli(&self) -> bool {
        matches!(self, Self::Claude | Self::Openrouter)
    }
}

/// How much of the working tree a role's workers can reach.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Isolation {
    /// Own git worktree on its own branch. Parallel-safe. The default for anything that writes.
    #[default]
    Worktree,
    /// Throwaway worktree *and* edit tools denied. The denial states intent; the worktree
    /// means a model that writes anyway touches nothing real.
    Readonly,
    /// The project root itself, the way Claude Code already works. Serialized by an
    /// advisory lock — at most one shared worker at a time, or they clobber each other.
    Shared,
    /// No filesystem at all. For summarize/classify/draft work.
    None,
}

impl Isolation {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Worktree => "worktree",
            Self::Readonly => "readonly",
            Self::Shared => "shared",
            Self::None => "none",
        }
    }

    /// Whether changes made under this mode can ever be landed.
    pub fn is_mergeable(&self) -> bool {
        matches!(self, Self::Worktree)
    }
}

/// Built-in tools every Claude-backed role gets, whatever it lists: reading needs no
/// approval, so these were always usable, and a role that can't look can't work.
pub const BASELINE_TOOLS: &[&str] = &["Read", "Grep", "Glob"];

/// Tools denied to readonly roles regardless of what the role config asks for.
pub const READONLY_DENIED_TOOLS: &[&str] = &["Edit", "Write", "NotebookEdit", "MultiEdit"];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Role {
    pub provider: Provider,

    #[serde(default)]
    pub model: Option<String>,

    #[serde(default)]
    pub isolation: Isolation,

    /// Passed to the backing CLI as its allow-list. Ignored by `openai_compat`.
    #[serde(default)]
    pub tools: Vec<String>,

    /// Appended to the worker's system prompt — what this role is for.
    #[serde(default)]
    pub brief: Option<String>,

    /// Claude CLI permission mode, e.g. `acceptEdits`.
    #[serde(default)]
    pub permission_mode: Option<String>,

    /// Endpoint for `openai_compat` (Ollama: `http://localhost:11434/v1`).
    #[serde(default)]
    pub base_url: Option<String>,

    /// Extra `-c key=value` config overrides for the Codex CLI. This is how a local
    /// model is given an agent loop: `model_provider = "ollama"`.
    #[serde(default)]
    pub provider_opts: BTreeMap<String, String>,

    /// Where to send this role's work when the primary backend is rate-limited.
    #[serde(default)]
    pub fallback_role: Option<String>,

    /// The model for easy tasks and for hard ones. A Claude role that edits files and
    /// names an alias (`haiku`, `sonnet`, `opus`) steps one down or up without these; any
    /// other role changes model only where they are set. See [`crate::difficulty`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub easy_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_model: Option<String>,

    /// Runaway-loop rail for agentic backends.
    #[serde(default)]
    pub max_turns: Option<u32>,
}

impl Role {
    /// Who bills this role's usage, as the budget meter groups it: OpenRouter for any
    /// role that calls it, whichever way, otherwise the provider itself.
    pub fn billed_as(&self) -> &'static str {
        let openrouter_url = self
            .base_url
            .as_deref()
            .is_some_and(crate::openrouter::is_openrouter_url);
        match self.provider {
            Provider::OpenaiCompat if openrouter_url => Provider::Openrouter.as_str(),
            provider => provider.as_str(),
        }
    }

    /// The role's allow-list, minus anything its isolation mode forbids.
    pub fn effective_tools(&self) -> Vec<String> {
        if self.isolation == Isolation::Readonly {
            self.tools
                .iter()
                .filter(|t| !READONLY_DENIED_TOOLS.contains(&t.as_str()))
                .cloned()
                .collect()
        } else {
            self.tools.clone()
        }
    }

    /// The built-in tools the CLI should define for this role, for `--tools`.
    ///
    /// `tools` only says what runs without asking; every other built-in is still
    /// described to the model on every request. With no one to ask, a worker can't use
    /// those anyway, so defining only these changes nothing it can do and drops roughly
    /// 28k tokens from every request (measured: 36.4k → 8.4k for a builder).
    ///
    /// A rule such as `Bash(npm test:*)` defines `Bash`; MCP tools aren't built-ins and
    /// are left to `--mcp-config`. Names the CLI doesn't know are ignored by it.
    pub fn builtin_tools(&self) -> Vec<String> {
        let mut tools: Vec<String> = BASELINE_TOOLS.iter().map(|t| t.to_string()).collect();
        for rule in self.effective_tools() {
            let name = rule.split('(').next().unwrap_or_default().trim();
            if name.is_empty() || name.starts_with("mcp__") || tools.iter().any(|t| t == name) {
                continue;
            }
            tools.push(name.to_string());
        }
        tools
    }

    /// Tools to pass to `--disallowedTools`. Belt to `effective_tools`' braces: a role
    /// that never listed `Edit` still gets it explicitly denied, so a backend that
    /// enables tools by default can't sneak one in.
    pub fn denied_tools(&self) -> Vec<String> {
        if self.isolation == Isolation::Readonly {
            READONLY_DENIED_TOOLS
                .iter()
                .map(|s| s.to_string())
                .collect()
        } else {
            Vec::new()
        }
    }
}

/// How a fresh worktree is made usable before a worker starts in it.
///
/// `git worktree add` checks out tracked files and nothing else: no `.env`, no
/// `node_modules`, no build output. A builder told to "run the tests" in such a tree
/// fails on its first command, so a project that needs bootstrapping declares it here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeSetup {
    /// Gitignored files to copy in from the project root, e.g. `.env`. Missing entries
    /// are skipped rather than failing: not every project has every file.
    ///
    /// Copied, never symlinked — a symlinked `.env` means a worker editing it silently
    /// rewrites the real one.
    #[serde(default)]
    pub copy: Vec<String>,

    /// Gitignored folders to clone in from the project root, e.g. `node_modules` or
    /// `target`, so a worker starts with dependencies and build output already there.
    ///
    /// A copy-on-write clone (APFS `clonefile` on macOS, a reflink elsewhere): instant
    /// and taking no extra disk, and still a separate copy, so a worker can't change the
    /// project's own. Where the disk can't clone, the entry is skipped rather than copied
    /// in full, and `setup` installs as it would have anyway. Entries git doesn't ignore
    /// are skipped too, so a clone can never turn up in a worker's diff.
    #[serde(default)]
    pub clone: Vec<String>,

    /// Shell commands run in the worktree, in order, after `copy` and `clone`.
    ///
    /// Install dependencies here (`npm ci`, `uv sync`). Do not symlink `node_modules`
    /// from the project root: bundlers reject module paths outside the tree.
    #[serde(default)]
    pub setup: Vec<String>,

    /// Ceiling for each `setup` command. A cold `npm ci` is slow, but a command that
    /// waits on a prompt would otherwise hang the worker forever.
    #[serde(default = "default_setup_timeout")]
    pub timeout_secs: u64,
}

fn default_setup_timeout() -> u64 {
    600
}

impl Default for WorktreeSetup {
    fn default() -> Self {
        Self {
            copy: Vec::new(),
            clone: Vec::new(),
            setup: Vec::new(),
            timeout_secs: default_setup_timeout(),
        }
    }
}

impl WorktreeSetup {
    pub fn is_empty(&self) -> bool {
        self.copy.is_empty() && self.clone.is_empty() && self.setup.is_empty()
    }

    fn validate(&self) -> Result<()> {
        let lists = [("copy", &self.copy), ("clone", &self.clone)];
        for (list, entry) in lists
            .iter()
            .flat_map(|(l, e)| e.iter().map(move |x| (l, x)))
        {
            let path = Path::new(entry);
            if path.is_absolute() {
                bail!("worktree.{list} entry `{entry}` must be relative to the project root");
            }
            // A `..` entry would pull files from outside the project into every worktree.
            if path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                bail!("worktree.{list} entry `{entry}` may not escape the project root with `..`");
            }
            if path.as_os_str().is_empty()
                || path.starts_with(".harness")
                || path.starts_with(".git")
            {
                bail!("worktree.{list} entry `{entry}` names something that can't be copied in");
            }
        }
        if self.timeout_secs == 0 {
            bail!("worktree.timeout_secs must be greater than zero");
        }
        Ok(())
    }
}

/// What checks a worker's branch before its merge is put in front of a person.
///
/// Every field is optional. With none set, only the free, deterministic checks run and
/// the change is reported as unverified — never as verified when nothing ran.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyConfig {
    /// Shell commands run in a fresh checkout of the branch, e.g. `cargo test`.
    #[serde(default)]
    pub commands: Vec<String>,

    /// Ceiling for each command, so a test suite waiting on input cannot hang forever.
    #[serde(default = "default_verify_timeout")]
    pub timeout_secs: u64,

    /// Role that reviews the change first. Ideally cheap: a local model costs nothing.
    #[serde(default)]
    pub reviewer: Option<String>,

    /// Role that takes a second look, only when the first reviewer calls the change
    /// medium or high risk — so the expensive model is spent where it matters.
    #[serde(default)]
    pub escalate_to: Option<String>,

    /// How many times a change whose checks fail is sent back to its worker, with what
    /// failed, before the person sees it. 0 shows every failure to the person as it is.
    #[serde(default = "default_fix_rounds")]
    pub fix_rounds: u32,

    /// Review a change with another vendor's model than the one that wrote it, when one
    /// can run (see [`crate::cross_review`]). On by default; it does nothing until a
    /// second vendor's reviewer is installed.
    #[serde(default = "default_cross_review")]
    pub cross_review: bool,

    /// How to serve the app, for screenshots of a change before and after on its card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<crate::proof::PreviewConfig>,
}

pub fn default_cross_review() -> bool {
    true
}

fn default_verify_timeout() -> u64 {
    900
}

pub fn default_fix_rounds() -> u32 {
    2
}

/// The most automatic fix rounds a project may set; past this, a change is stuck.
pub const MAX_FIX_ROUNDS: u32 = 5;

impl Default for VerifyConfig {
    fn default() -> Self {
        Self {
            commands: Vec::new(),
            timeout_secs: default_verify_timeout(),
            reviewer: None,
            escalate_to: None,
            fix_rounds: default_fix_rounds(),
            cross_review: true,
            preview: None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RoleRegistry {
    #[serde(default)]
    pub roles: BTreeMap<String, Role>,

    /// Which role the head chat delegates through by default when it names none.
    #[serde(default)]
    pub default_role: Option<String>,

    /// Bootstrap applied to every worktree this project creates.
    #[serde(default)]
    pub worktree: WorktreeSetup,

    /// Checks run on a worker's branch before its merge is reviewed.
    #[serde(default)]
    pub verify: VerifyConfig,

    /// How many workers run at once, and for how long.
    #[serde(default)]
    pub limits: Limits,
}

/// Rails on the fleet as a whole, so a burst of delegations or one hung CLI can't take
/// over the machine or a subscription window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    /// Workers running at once; any more wait their turn as queued. Each one is a CLI
    /// process, often a worktree setup, and a share of the same subscription.
    #[serde(default = "default_max_parallel_workers")]
    pub max_parallel_workers: usize,
    /// Minutes a worker may run before it is stopped, what it wrote kept on its branch.
    #[serde(default = "default_worker_timeout_mins")]
    pub worker_timeout_mins: u64,
    /// Fresh tokens (input, cache writes and output; cache reads, which cost a tenth, not
    /// counted) this project may spend in any five hours before new work is refused.
    /// `None` is no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_tokens_5h: Option<u64>,
    /// Edit work (worktree and shared workers) on Claude or Codex waits for the five-hour
    /// window to reset once that window is this many percent used. 0 never holds.
    #[serde(default = "default_hold_at_window_percent")]
    pub hold_at_window_percent: u8,
    /// A worker whose role's subscription has used this many percent of its five-hour
    /// window goes to the role's `fallback_role` instead, when that has clearly more
    /// room: a local model, or another subscription well under. 0 never moves work
    /// early (a rate-limited provider still sheds to the fallback).
    #[serde(default = "default_shift_at_window_percent")]
    pub shift_at_window_percent: u8,
    /// Seconds a worker may go without a sign of progress (three times as long while one
    /// of its tools runs) before it is stopped and given one more go. 0 never stops one
    /// for being quiet; a worker repeating the same call is still caught.
    #[serde(default = "default_stall_secs")]
    pub stall_secs: u64,
    /// Seconds to wait before retrying a worker whose provider failed (overloaded, a
    /// gateway error, a dropped connection).
    #[serde(default = "default_retry_after_secs")]
    pub retry_after_secs: u64,
    /// Run easy tasks on a lighter model than the role's own and hard ones on a stronger
    /// one. See [`crate::difficulty`].
    #[serde(default = "default_match_difficulty")]
    pub match_difficulty: bool,
}

pub fn default_match_difficulty() -> bool {
    true
}

fn default_stall_secs() -> u64 {
    600
}

fn default_retry_after_secs() -> u64 {
    30
}

pub fn default_shift_at_window_percent() -> u8 {
    80
}

pub fn default_hold_at_window_percent() -> u8 {
    90
}

fn default_max_parallel_workers() -> usize {
    4
}

fn default_worker_timeout_mins() -> u64 {
    90
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_parallel_workers: default_max_parallel_workers(),
            worker_timeout_mins: default_worker_timeout_mins(),
            budget_tokens_5h: None,
            hold_at_window_percent: default_hold_at_window_percent(),
            stall_secs: default_stall_secs(),
            retry_after_secs: default_retry_after_secs(),
            shift_at_window_percent: default_shift_at_window_percent(),
            match_difficulty: default_match_difficulty(),
        }
    }
}

impl RoleRegistry {
    pub fn from_toml(src: &str) -> Result<Self> {
        let registry: RoleRegistry = toml::from_str(src).context("parsing role registry")?;
        registry.validate()?;
        Ok(registry)
    }

    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let src = std::fs::read_to_string(path)
            .with_context(|| format!("reading role registry at {}", path.display()))?;
        Self::from_toml(&src)
    }

    pub fn get(&self, name: &str) -> Result<&Role> {
        self.roles.get(name).with_context(|| {
            format!(
                "no role named `{name}`; known roles: {}",
                self.role_names().join(", ")
            )
        })
    }

    pub fn role_names(&self) -> Vec<String> {
        self.roles.keys().cloned().collect()
    }

    /// Run the registry's own rules over this registry.
    ///
    /// Role editing builds a one-role registry from a proposed change and calls this, so
    /// "is this role legal" has exactly one definition rather than two that can drift.
    pub fn check(&self) -> Result<()> {
        self.validate()
    }

    fn validate(&self) -> Result<()> {
        if self.roles.is_empty() {
            bail!("role registry defines no roles");
        }
        if self.limits.max_parallel_workers == 0 {
            bail!("limits.max_parallel_workers must be at least 1");
        }
        if self.limits.worker_timeout_mins == 0 {
            bail!("limits.worker_timeout_mins must be greater than zero");
        }
        if self.limits.hold_at_window_percent > 100 {
            bail!("limits.hold_at_window_percent is a percentage: 0 to 100, where 0 never holds");
        }
        if self.limits.budget_tokens_5h == Some(0) {
            bail!("limits.budget_tokens_5h must be greater than zero, or left out for no limit");
        }

        for (name, role) in &self.roles {
            if role.provider == Provider::OpenaiCompat && role.base_url.is_none() {
                bail!("role `{name}` uses openai_compat but sets no base_url");
            }
            if role.provider == Provider::OpenaiCompat && role.isolation != Isolation::None {
                bail!(
                    "role `{name}` uses openai_compat with isolation `{}`, but that backend has no \
                     filesystem access; use isolation = \"none\"",
                    role.isolation.as_str()
                );
            }
            if role.provider == Provider::Openrouter {
                match role.model.as_deref() {
                    None => bail!(
                        "role `{name}` uses openrouter but names no model; set model to an \
                         OpenRouter id such as \"qwen/qwen3-coder\""
                    ),
                    Some(model) if !crate::openrouter::valid_slug(model) => bail!(
                        "role `{name}`: `{model}` is not an OpenRouter model id (vendor/model)"
                    ),
                    Some(_) => {}
                }
            }
            for (field, model) in [
                ("easy_model", &role.easy_model),
                ("hard_model", &role.hard_model),
            ] {
                let Some(model) = model else { continue };
                if model.trim().is_empty() {
                    bail!("role `{name}`: {field} is empty; name a model or leave it out");
                }
                if role.provider == Provider::Openrouter && !crate::openrouter::valid_slug(model) {
                    bail!(
                        "role `{name}`: {field} `{model}` is not an OpenRouter model id \
                         (vendor/model)"
                    );
                }
            }
            if let Some(fallback) = &role.fallback_role {
                if !self.roles.contains_key(fallback) {
                    bail!("role `{name}` falls back to `{fallback}`, which is not defined");
                }
                if fallback == name {
                    bail!("role `{name}` falls back to itself");
                }
            }
        }

        if let Some(default) = &self.default_role {
            if !self.roles.contains_key(default) {
                bail!("default_role `{default}` is not defined");
            }
        }

        self.worktree.validate()?;

        // A reviewer looks and reports. One that can write — its own worktree, or the
        // project root itself under `shared` — could change the very thing it is judging.
        for (field, reviewer) in [
            ("reviewer", &self.verify.reviewer),
            ("escalate_to", &self.verify.escalate_to),
        ] {
            let Some(name) = reviewer else { continue };
            let role = self
                .roles
                .get(name)
                .with_context(|| format!("verify.{field} names `{name}`, which is not defined"))?;
            if !matches!(role.isolation, Isolation::Readonly | Isolation::None) {
                bail!(
                    "verify.{field} role `{name}` has isolation `{}`; a reviewer must be \
                     `readonly` or `none` so it cannot change what it reviews",
                    role.isolation.as_str()
                );
            }
        }
        if let Some(preview) = &self.verify.preview {
            preview.validate()?;
        }
        if self.verify.fix_rounds > MAX_FIX_ROUNDS {
            bail!("verify.fix_rounds is at most {MAX_FIX_ROUNDS}");
        }
        if self.verify.timeout_secs == 0 {
            bail!("verify.timeout_secs must be greater than zero");
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
default_role = "builder"

[roles.builder]
provider = "claude"
model = "sonnet"
isolation = "worktree"
tools = ["Read", "Edit", "Bash"]
fallback_role = "local_builder"

[roles.local_builder]
provider = "codex"
model = "qwen3.6:35b-a3b"
isolation = "worktree"
provider_opts = { model_provider = "ollama" }

[roles.tester]
provider = "codex"
isolation = "readonly"
tools = ["Read", "Bash", "Edit"]

[roles.summarizer]
provider = "openai_compat"
base_url = "http://localhost:11434/v1"
model = "gemma4:12b"
isolation = "none"
"#;

    #[test]
    fn parses_a_full_registry() {
        let reg = RoleRegistry::from_toml(SAMPLE).unwrap();
        assert_eq!(reg.role_names().len(), 4);
        assert_eq!(reg.default_role.as_deref(), Some("builder"));

        let local = reg.get("local_builder").unwrap();
        assert_eq!(local.provider, Provider::Codex);
        // The trick that gives a local model a real agent loop.
        assert_eq!(local.provider_opts.get("model_provider").unwrap(), "ollama");
    }

    #[test]
    fn readonly_strips_edit_tools_and_denies_them() {
        let reg = RoleRegistry::from_toml(SAMPLE).unwrap();
        let tester = reg.get("tester").unwrap();

        // `Edit` was listed, but the isolation mode outranks the role's own list.
        assert_eq!(tester.effective_tools(), vec!["Read", "Bash"]);
        assert!(tester.denied_tools().contains(&"Edit".to_string()));
    }

    #[test]
    fn only_the_tools_a_role_can_use_are_defined() {
        let reg = RoleRegistry::from_toml(SAMPLE).unwrap();
        // Rules become their tool; reading is always there.
        let mut builder = reg.get("builder").unwrap().clone();
        builder.tools = vec![
            "Read".into(),
            "Edit".into(),
            "Bash(npm test:*)".into(),
            "Bash(git status)".into(),
            "mcp__github__get_issue".into(),
        ];
        assert_eq!(
            builder.builtin_tools(),
            ["Read", "Grep", "Glob", "Edit", "Bash"]
        );

        // Read-only: what isolation forbids is never defined, whatever was listed.
        let tester = reg.get("tester").unwrap();
        assert_eq!(tester.builtin_tools(), ["Read", "Grep", "Glob", "Bash"]);

        // A role listing nothing can still look around.
        let summarizer = reg.get("summarizer").unwrap();
        assert_eq!(summarizer.builtin_tools(), ["Read", "Grep", "Glob"]);
    }

    #[test]
    fn worktree_roles_keep_their_tools() {
        let reg = RoleRegistry::from_toml(SAMPLE).unwrap();
        let builder = reg.get("builder").unwrap();
        assert_eq!(builder.effective_tools(), vec!["Read", "Edit", "Bash"]);
        assert!(builder.denied_tools().is_empty());
    }

    #[test]
    fn rejects_openai_compat_without_base_url() {
        let err = RoleRegistry::from_toml(
            r#"
            [roles.x]
            provider = "openai_compat"
            isolation = "none"
            "#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("no base_url"), "{err}");
    }

    #[test]
    fn rejects_openai_compat_claiming_filesystem_isolation() {
        let err = RoleRegistry::from_toml(
            r#"
            [roles.x]
            provider = "openai_compat"
            base_url = "http://localhost:11434/v1"
            isolation = "worktree"
            "#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("no filesystem access"), "{err}");
    }

    #[test]
    fn an_openrouter_role_needs_a_model_id() {
        let ok = RoleRegistry::from_toml(
            r#"
            [roles.builder]
            provider = "openrouter"
            model = "qwen/qwen3-coder"
            "#,
        )
        .unwrap();
        let builder = ok.get("builder").unwrap();
        assert_eq!(builder.provider, Provider::Openrouter);
        assert!(builder.provider.runs_claude_cli());
        assert_eq!(builder.isolation, Isolation::Worktree);

        let missing = RoleRegistry::from_toml("[roles.x]\nprovider = \"openrouter\"\n")
            .unwrap_err()
            .to_string();
        assert!(missing.contains("names no model"), "{missing}");

        let flag = RoleRegistry::from_toml(
            "[roles.x]\nprovider = \"openrouter\"\nmodel = \"--dangerously\"\n",
        )
        .unwrap_err()
        .to_string();
        assert!(flag.contains("not an OpenRouter model id"), "{flag}");
    }

    #[test]
    fn rejects_dangling_and_self_referential_fallbacks() {
        let dangling = RoleRegistry::from_toml(
            r#"
            [roles.x]
            provider = "claude"
            fallback_role = "nope"
            "#,
        )
        .unwrap_err();
        assert!(dangling.to_string().contains("not defined"), "{dangling}");

        let looped = RoleRegistry::from_toml(
            r#"
            [roles.x]
            provider = "claude"
            fallback_role = "x"
            "#,
        )
        .unwrap_err();
        assert!(
            looped.to_string().contains("falls back to itself"),
            "{looped}"
        );
    }

    #[test]
    fn parses_the_worktree_bootstrap_block() {
        let registry = RoleRegistry::from_toml(
            r#"
default_role = "builder"

[worktree]
copy = [".env", ".env.local"]
setup = ["npm ci"]

[roles.builder]
provider = "claude"
isolation = "worktree"
"#,
        )
        .unwrap();

        assert_eq!(registry.worktree.copy, [".env", ".env.local"]);
        assert_eq!(registry.worktree.setup, ["npm ci"]);
        assert_eq!(
            registry.worktree.timeout_secs, 600,
            "should fall back to the default"
        );
    }

    #[test]
    fn clone_entries_follow_the_same_rules_as_copy() {
        let ok = RoleRegistry::from_toml(
            "[worktree]\nclone = [\"node_modules\", \"target\"]\n\n[roles.b]\nprovider = \"claude\"\n",
        )
        .unwrap();
        assert_eq!(ok.worktree.clone, ["node_modules", "target"]);
        assert!(!ok.worktree.is_empty());

        for bad in ["../elsewhere", "/abs", ".git", ".harness/worktrees"] {
            let source =
                format!("[worktree]\nclone = [\"{bad}\"]\n\n[roles.b]\nprovider = \"claude\"\n");
            assert!(RoleRegistry::from_toml(&source).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_fleet_without_a_worktree_block_bootstraps_nothing() {
        let registry = RoleRegistry::from_toml(SAMPLE).unwrap();
        assert!(registry.worktree.is_empty());
    }

    #[test]
    fn rejects_copy_entries_that_escape_the_project() {
        // `..` would pull files from outside the project into every worker's tree.
        for entry in ["../../.ssh/id_rsa", "/etc/passwd"] {
            let source = format!(
                r#"
[worktree]
copy = ["{entry}"]

[roles.builder]
provider = "claude"
isolation = "worktree"
"#
            );
            let error = RoleRegistry::from_toml(&source)
                .expect_err("should reject `{entry}`")
                .to_string();
            assert!(
                error.contains("escape the project root") || error.contains("must be relative"),
                "got: {error}"
            );
        }
    }

    #[test]
    fn only_worktree_isolation_can_be_merged() {
        assert!(Isolation::Worktree.is_mergeable());
        assert!(!Isolation::Readonly.is_mergeable());
        assert!(!Isolation::Shared.is_mergeable());
        assert!(!Isolation::None.is_mergeable());
    }

    #[test]
    fn verify_is_optional_and_parsed_when_present() {
        let bare = RoleRegistry::from_toml(SAMPLE).unwrap();
        assert_eq!(bare.verify, VerifyConfig::default());

        let with =
            format!("{SAMPLE}\n[verify]\ncommands = [\"cargo test\"]\nreviewer = \"tester\"\n");
        let registry = RoleRegistry::from_toml(&with).unwrap();
        assert_eq!(registry.verify.commands, ["cargo test"]);
        assert_eq!(registry.verify.reviewer.as_deref(), Some("tester"));
        assert_eq!(registry.verify.timeout_secs, 900);
    }

    #[test]
    fn a_reviewer_that_could_write_is_refused() {
        let unknown = format!("{SAMPLE}\n[verify]\nreviewer = \"nobody\"\n");
        assert!(RoleRegistry::from_toml(&unknown)
            .unwrap_err()
            .to_string()
            .contains("not defined"));

        let writer = format!("{SAMPLE}\n[verify]\nescalate_to = \"builder\"\n");
        let err = RoleRegistry::from_toml(&writer).unwrap_err().to_string();
        assert!(err.contains("cannot change what it reviews"), "{err}");
    }
}
