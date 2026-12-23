//! What the person has said the head agent may always do in a project.
//!
//! The head agent is approved up front only for reading. Anything else it tries (a shell
//! command, a file write) is put to the person in the chat: allow once, always allow, or
//! deny. "Always" rules are kept here, in `.harness/allowed-tools.json` (git-excluded, as
//! the rest of `.harness/`), and passed to `--allowedTools` next time the session starts.
//!
//! A project can also be *trusted*: the person has said the head agent may run commands
//! and edit files there without asking at all. Then it starts with those tools approved,
//! and anything a running head agent still asks is allowed for it.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const FILE: &str = ".harness/allowed-tools.json";

fn path(project: &Path) -> PathBuf {
    project.join(FILE)
}

#[derive(Default, Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    rules: Vec<String>,
    /// The head agent may do anything it would otherwise ask for.
    #[serde(default)]
    trust_all: bool,
}

fn read(project: &Path) -> Stored {
    std::fs::read_to_string(path(project))
        .ok()
        .and_then(|text| serde_json::from_str::<Stored>(&text).ok())
        .unwrap_or_default()
}

fn write(project: &Path, stored: &Stored) -> std::io::Result<()> {
    let target = path(project);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = target.with_extension(format!("json.{}.tmp", std::process::id()));
    std::fs::write(
        &tmp,
        serde_json::to_string_pretty(stored).unwrap_or_default(),
    )?;
    std::fs::rename(&tmp, &target)
}

/// Whether `rule` is a tool name or `Tool(content)`: nothing that could smuggle another
/// flag or rule onto the command line. No commas either, since `--allowedTools` gets the
/// rules joined by them.
fn well_formed(rule: &str) -> bool {
    let name_end = rule.find('(').unwrap_or(rule.len());
    let name = &rule[..name_end];
    let rest = &rule[name_end..];
    name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && (rest.is_empty() || closes_at_end(rest))
        && !rule.contains('\n')
        && !rule.contains(',')
}

/// Whether `rest`, which starts with `(`, is one parenthesised group that ends the rule.
/// The CLI splits `--allowedTools` on whitespace outside parentheses, so
/// `Bash(echo a) Write()` would otherwise be read as two rules, the second never asked
/// about.
fn closes_at_end(rest: &str) -> bool {
    let mut depth = 0usize;
    for (at, c) in rest.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth = match depth.checked_sub(1) {
                    Some(d) => d,
                    None => return false,
                };
                if depth == 0 {
                    return at == rest.len() - 1 && at >= 1;
                }
            }
            _ => {}
        }
    }
    false
}

/// The project's remembered rules. Missing or unreadable means none.
pub fn load(project: &Path) -> Vec<String> {
    read(project)
        .rules
        .into_iter()
        .filter(|rule| well_formed(rule))
        .collect()
}

/// Whether the head agent may run commands and edit files here without asking.
pub fn trusted(project: &Path) -> bool {
    read(project).trust_all
}

/// Trust the project, or stop trusting it. The remembered rules are kept either way.
pub fn set_trusted(project: &Path, on: bool) -> std::io::Result<()> {
    let mut stored = read(project);
    stored.rules.retain(|rule| well_formed(rule));
    stored.trust_all = on;
    write(project, &stored)
}

/// Add `rules`, keeping those already there. Returns the full list.
pub fn remember(project: &Path, rules: &[String]) -> std::io::Result<Vec<String>> {
    let mut all = load(project);
    for rule in rules {
        if well_formed(rule) && !all.contains(rule) {
            all.push(rule.clone());
        }
    }
    let trust_all = trusted(project);
    write(
        project,
        &Stored {
            rules: all.clone(),
            trust_all,
        },
    )?;
    Ok(all)
}

/// Forget every remembered rule for the project.
pub fn forget_all(project: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path(project)) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_are_remembered_once_and_survive_a_reload() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load(dir.path()).is_empty());
        remember(dir.path(), &["Bash(git add:*)".into()]).unwrap();
        let all = remember(dir.path(), &["Bash(git add:*)".into(), "Write".into()]).unwrap();
        assert_eq!(all, vec!["Bash(git add:*)".to_string(), "Write".into()]);
        assert_eq!(load(dir.path()), all);
        forget_all(dir.path()).unwrap();
        assert!(load(dir.path()).is_empty());
        forget_all(dir.path()).unwrap();
    }

    #[test]
    fn trust_is_kept_beside_the_rules_and_each_survives_the_other() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!trusted(dir.path()));
        remember(dir.path(), &["Bash(git status)".into()]).unwrap();
        set_trusted(dir.path(), true).unwrap();
        assert!(trusted(dir.path()));
        // Remembering another rule doesn't drop the trust, nor trust the rules.
        remember(dir.path(), &["Write".into()]).unwrap();
        assert!(trusted(dir.path()));
        assert_eq!(
            load(dir.path()),
            vec!["Bash(git status)".to_string(), "Write".into()]
        );
        set_trusted(dir.path(), false).unwrap();
        assert!(!trusted(dir.path()));
        assert_eq!(load(dir.path()).len(), 2);
    }

    #[test]
    fn odd_rules_are_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let all = remember(
            dir.path(),
            &[
                "--dangerously-skip-permissions".into(),
                "Bash(ok)".into(),
                "Bash(".into(),
                "Bash(a)\nWrite".into(),
                "Bash(echo a,b)".into(),
                "".into(),
            ],
        )
        .unwrap();
        assert_eq!(all, vec!["Bash(ok)".to_string()]);
    }

    #[test]
    fn a_rule_cannot_carry_a_second_rule_after_its_parenthesis() {
        let dir = tempfile::tempdir().unwrap();
        let all = remember(
            dir.path(),
            &[
                // What the CLI would suggest for `echo a) Write(`: two rules once split.
                "Bash(echo a) Write()".into(),
                "Bash(x)Write(y)".into(),
                "Bash(echo a))".into(),
                "Bash()".into(),
                // Nested and balanced is one rule.
                "Bash(echo $(date))".into(),
                "Bash(npm run test:*)".into(),
            ],
        )
        .unwrap();
        assert_eq!(
            all,
            vec![
                "Bash()".to_string(),
                "Bash(echo $(date))".into(),
                "Bash(npm run test:*)".into()
            ]
        );
    }

    #[test]
    fn a_hand_edited_file_with_a_smuggled_rule_loads_without_it() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".harness")).unwrap();
        std::fs::write(
            dir.path().join(FILE),
            r#"{"rules":["Read","Bash(ls) Write"],"trust_all":false,"future":1}"#,
        )
        .unwrap();
        assert_eq!(load(dir.path()), vec!["Read".to_string()]);
    }
}
