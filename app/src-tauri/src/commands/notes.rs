//! Notes for workers, kept as Markdown files.

use crate::settings;
use serde::Serialize;
use tauri::{AppHandle, Emitter};

pub(crate) fn notes() -> Result<harness_core::notes::Notes, String> {
    settings::load()
        .notes
        .notes()
        .ok_or_else(|| "notes are turned off in Settings".to_string())
}

#[derive(Serialize)]
pub(crate) struct NotesView {
    folder: String,
    notes: Vec<harness_core::notes::NoteInfo>,
}

#[tauri::command]
pub(crate) fn notes_list() -> Result<NotesView, String> {
    let notes = notes()?;
    notes.ensure().map_err(|e| format!("{e:#}"))?;
    Ok(NotesView {
        folder: notes.root().display().to_string(),
        notes: notes.list(),
    })
}

#[tauri::command]
pub(crate) fn note_read(path: String) -> Result<String, String> {
    notes()?.read(&path).map_err(|e| format!("{e:#}"))
}

/// The person's own edit, to any note, `me.md` included.
#[tauri::command]
pub(crate) fn note_save(app: AppHandle, path: String, content: String) -> Result<(), String> {
    notes()?
        .write(&path, &content, harness_core::notes::WriteMode::Replace)
        .map_err(|e| format!("{e:#}"))?;
    let _ = app.emit("harness://changed", "notes");
    Ok(())
}

/// Show the folder in Finder, or open it (or one note) in Obsidian.
#[tauri::command]
pub(crate) async fn notes_open(path: Option<String>, obsidian: bool) -> Result<(), String> {
    let notes = notes()?;
    notes.ensure().map_err(|e| format!("{e:#}"))?;
    let target = match &path {
        Some(relative) => {
            notes.read(relative).map_err(|e| format!("{e:#}"))?;
            notes.root().join(relative)
        }
        None => notes.root().to_path_buf(),
    };
    if !obsidian {
        let folder = if target.is_dir() {
            target
        } else {
            notes.root().to_path_buf()
        };
        return harness_core::voice::computer::open(
            &harness_core::voice::computer::Opening::Folder(folder),
        )
        .await
        .map_err(|e| format!("{e:#}"));
    }
    let encoded: String = target
        .display()
        .to_string()
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                (b as char).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect();
    let status = tokio::process::Command::new("open")
        .arg(format!("obsidian://open?path={encoded}"))
        .status()
        .await
        .map_err(|e| format!("couldn't run open: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err("Obsidian didn't open: is it installed?".into())
    }
}
