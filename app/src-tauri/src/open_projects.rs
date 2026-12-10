//! Which projects were open, and which was in front, so the next launch puts them back.
//!
//! Without this every launch opened only Home, and a project's conversation (kept in its
//! own `.harness/sessions.db`) was out of sight until the project was opened again by
//! hand: it looked as if the chats were gone. Home itself is never listed; it always
//! opens.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const FILE: &str = "open-projects.json";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OpenProjects {
    /// Canonical project paths, in the order they were opened.
    pub projects: Vec<String>,
    /// The one in front, if it was a project rather than Home.
    pub active: Option<String>,
}

impl OpenProjects {
    /// What to remember now: everything remembered before stays, in its order, and
    /// anything newly open is added at the end.
    ///
    /// Nothing is dropped here just because it isn't open at this moment. At launch the
    /// projects come back one at a time, and one may fail to open (a broken `roles.toml`,
    /// a drive not mounted yet); a save in between used to forget every project not back
    /// yet, so they never came back. A project leaves the list only when the person
    /// closes it ([`Self::without`]) or its folder is gone ([`Self::existing`]).
    pub fn updated(self, open: &[String], active: Option<String>) -> Self {
        let mut projects = self.projects;
        for p in open {
            if !projects.contains(p) {
                projects.push(p.clone());
            }
        }
        let active = active.filter(|a| projects.contains(a));
        Self { projects, active }
    }

    /// The person closed `project`: the next launch leaves it out.
    pub fn without(mut self, project: &str) -> Self {
        self.projects.retain(|p| p != project);
        if self.active.as_deref() == Some(project) {
            self.active = None;
        }
        self
    }

    /// Only the projects whose folders are still there.
    pub fn existing(mut self) -> Self {
        self.projects.retain(|p| Path::new(p).is_dir());
        let projects = &self.projects;
        self.active = self.active.filter(|a| projects.contains(a));
        self
    }
}

/// One change to the file at a time: a read, a change and a write, so two saves made at
/// once (a focus and a project the head agent added) can't undo each other.
pub fn edit(
    path: &Path,
    change: impl FnOnce(OpenProjects) -> OpenProjects,
) -> Result<OpenProjects, String> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _held = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let before = load_from(path);
    let after = change(before.clone());
    if after != before {
        save_to(path, &after)?;
    }
    Ok(after)
}

pub fn path() -> Option<PathBuf> {
    Some(harness_core::extensions::app_data_dir()?.join(FILE))
}

/// Missing or unreadable means nothing to reopen: never a reason not to start.
pub fn load_from(path: &Path) -> OpenProjects {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

pub fn save_to(path: &Path, open: &OpenProjects) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    let text = serde_json::to_string_pretty(open).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn keeps_the_order_and_adds_what_opened() {
        let before = OpenProjects {
            projects: strings(&["/a", "/b", "/c"]),
            active: Some("/b".into()),
        };
        // /d opened; the map they come from has no order of its own.
        let after = before.updated(&strings(&["/d", "/c", "/a", "/b"]), Some("/d".into()));
        assert_eq!(after.projects, strings(&["/a", "/b", "/c", "/d"]));
        assert_eq!(after.active.as_deref(), Some("/d"));
    }

    #[test]
    fn a_save_while_projects_are_still_coming_back_forgets_none_of_them() {
        // Launch: only /a is back so far (or /b and /c failed to open) when something
        // saves. They must still be there for the next launch.
        let before = OpenProjects {
            projects: strings(&["/a", "/b", "/c"]),
            active: Some("/c".into()),
        };
        let after = before.updated(&strings(&["/a"]), Some("/c".into()));
        assert_eq!(after.projects, strings(&["/a", "/b", "/c"]));
        assert_eq!(after.active.as_deref(), Some("/c"));
    }

    #[test]
    fn closing_a_project_is_what_forgets_it() {
        let before = OpenProjects {
            projects: strings(&["/a", "/b"]),
            active: Some("/b".into()),
        };
        let after = before.without("/b");
        assert_eq!(after.projects, strings(&["/a"]));
        assert_eq!(after.active, None);
    }

    #[test]
    fn a_folder_that_is_gone_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let here = dir.path().display().to_string();
        let gone = dir.path().join("gone").display().to_string();
        let before = OpenProjects {
            projects: vec![gone.clone(), here.clone()],
            active: Some(gone),
        };
        let after = before.existing();
        assert_eq!(after.projects, vec![here]);
        assert_eq!(after.active, None);
    }

    #[test]
    fn edits_go_through_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        edit(&path, |o| {
            o.updated(&strings(&["/a", "/b"]), Some("/a".into()))
        })
        .unwrap();
        edit(&path, |o| o.updated(&strings(&["/b"]), None)).unwrap();
        assert_eq!(load_from(&path).projects, strings(&["/a", "/b"]));
        edit(&path, |o| o.without("/a")).unwrap();
        assert_eq!(load_from(&path).projects, strings(&["/b"]));
    }

    #[test]
    fn home_in_front_or_a_closed_project_is_no_project_in_front() {
        let open = strings(&["/a"]);
        let home = OpenProjects::default().updated(&open, Some("/Users/me/Meridian Home".into()));
        assert_eq!(home.active, None);
        let none = OpenProjects::default().updated(&open, None);
        assert_eq!(none.active, None);
    }

    #[test]
    fn round_trips_and_survives_a_missing_or_broken_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        assert_eq!(load_from(&path), OpenProjects::default());
        let open = OpenProjects {
            projects: strings(&["/a", "/b"]),
            active: Some("/a".into()),
        };
        save_to(&path, &open).unwrap();
        assert_eq!(load_from(&path), open);
        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(load_from(&path), OpenProjects::default());
    }
}
