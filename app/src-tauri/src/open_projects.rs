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

    /// Only the projects whose folders are still there, each spelled the way the app
    /// keys it (see [`crate::commands::sessions::project_key`]) and listed once.
    ///
    /// Without the respelling, an entry saved under another spelling (a symlink, a
    /// trailing slash, a folder since moved behind a link) opened under its canonical
    /// key, was saved again under that key beside the old one, and closing the project
    /// removed only one of them: it came back at every launch.
    ///
    /// A project on a drive that isn't connected (`/Volumes/<drive>/…` is not there at
    /// all) is kept: it is tried at the next launch rather than forgotten for good.
    pub fn existing(self) -> Self {
        let key = crate::commands::sessions::project_key;
        let mut projects: Vec<String> = Vec::new();
        for p in &self.projects {
            let path = Path::new(p);
            let kept = if path.is_dir() {
                key(p)
            } else if on_missing_volume(path) {
                p.clone()
            } else {
                continue;
            };
            if !projects.contains(&kept) {
                projects.push(kept);
            }
        }
        let active = self
            .active
            .map(|a| key(&a))
            .filter(|a| projects.contains(a));
        Self { projects, active }
    }
}

/// The root of the removable or network drive `path` is on, from where such drives are
/// mounted: `/Volumes/<drive>` on a Mac, `/media/<user>/<drive>`, `/run/media/<user>/<drive>`
/// or `/mnt/<drive>` on Linux.
fn volume_root(path: &Path) -> Option<PathBuf> {
    use std::path::Component;
    let mut parts = path.components();
    if parts.next() != Some(Component::RootDir) {
        return None;
    }
    let names: Vec<&std::ffi::OsStr> = parts
        .take(5)
        .map_while(|c| match c {
            Component::Normal(name) => Some(name),
            _ => None,
        })
        .collect();
    let depth = match names.as_slice() {
        [first, _, _, ..] if *first == "Volumes" || *first == "mnt" => 2,
        [first, _, _, _, ..] if *first == "media" => 3,
        [run, media, _, _, _, ..] if *run == "run" && *media == "media" => 4,
        _ => return None,
    };
    let mut root = PathBuf::from("/");
    root.extend(&names[..depth]);
    Some(root)
}

/// `path` is on a drive that isn't there right now.
fn on_missing_volume(path: &Path) -> bool {
    volume_root(path).is_some_and(|root| !root.exists())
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
    crate::atomic::write_json(path, open)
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
        // Kept as its key: on a Mac the temporary folder is behind a symlink.
        assert_eq!(
            after.projects,
            vec![crate::commands::sessions::project_key(&here)]
        );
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

    #[test]
    fn a_project_on_a_drive_that_is_not_connected_is_kept() {
        assert_eq!(
            volume_root(Path::new("/Volumes/Work SSD/code/app")),
            Some(PathBuf::from("/Volumes/Work SSD"))
        );
        assert_eq!(
            volume_root(Path::new("/media/me/usb/proj")),
            Some(PathBuf::from("/media/me/usb"))
        );
        assert_eq!(
            volume_root(Path::new("/run/media/me/usb/proj")),
            Some(PathBuf::from("/run/media/me/usb"))
        );
        assert_eq!(
            volume_root(Path::new("/mnt/nas/proj")),
            Some(PathBuf::from("/mnt/nas"))
        );
        // The drive itself is never a project folder worth keeping this way, and an
        // ordinary folder is not on a drive at all.
        assert_eq!(volume_root(Path::new("/Volumes/Work SSD")), None);
        assert_eq!(volume_root(Path::new("/Users/me/code/app")), None);
        assert_eq!(volume_root(Path::new("relative/Volumes/x/y")), None);

        let gone = "/Volumes/meridian-test-drive-that-is-not-there/app".to_string();
        let kept = OpenProjects {
            projects: vec![gone.clone()],
            active: Some(gone.clone()),
        }
        .existing();
        assert_eq!(kept.projects, vec![gone.clone()]);
        assert_eq!(kept.active, Some(gone));
    }

    #[test]
    fn two_spellings_of_one_folder_are_one_project() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("my project ✨");
        std::fs::create_dir(&real).unwrap();
        let canonical = real.canonicalize().unwrap().display().to_string();
        let mut spellings = vec![
            real.display().to_string(),
            format!("{}/", real.display()),
            dir.path().join("my project ✨/./").display().to_string(),
        ];
        #[cfg(unix)]
        {
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            spellings.push(link.display().to_string());
        }
        let open = OpenProjects {
            active: Some(spellings[1].clone()),
            projects: spellings,
        }
        .existing();
        assert_eq!(open.projects, vec![canonical.clone()]);
        assert_eq!(open.active, Some(canonical.clone()));
        // And closing it, by its key, forgets it for good.
        assert!(open.without(&canonical).projects.is_empty());
    }
}
