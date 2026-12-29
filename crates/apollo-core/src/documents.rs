//! The saved documents: `docs.json`, and the good file before it as `docs.json.bak`.

use crate::api::DocGetResult;
use crate::paths::write_atomic;
use schemars::JsonSchema;
use serde::Serialize;
use std::collections::BTreeMap;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

pub type Docs = BTreeMap<String, DocGetResult>;

/// How the saved documents came back when this core started.
#[derive(Serialize, JsonSchema, Clone, Copy, Debug, Default, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum DocumentsState {
    /// As they were saved, or none ever was.
    #[default]
    Ok,
    /// Their file was broken or gone: they are as before the last change.
    Recovered,
    /// Their file was broken, and there is no good one before it. There are none now.
    Lost,
    /// Their file is there but can't be read. Nothing is saved until it can be.
    Unreadable,
}

impl DocumentsState {
    /// What is wrong, for the log: not why, since that can quote a document.
    pub(crate) fn trouble(self) -> Option<&'static str> {
        Some(match self {
            DocumentsState::Ok => return None,
            DocumentsState::Recovered => {
                "the documents are as before their last change: their file was broken or gone, see apc server status"
            }
            DocumentsState::Lost => "the documents are lost: their file is broken, see apc server status",
            DocumentsState::Unreadable => {
                "the documents can't be read, and none are saved until they can be, see apc server status"
            }
        })
    }
}

/// The state of the documents, and why it isn't `ok`.
#[derive(Clone, Default)]
pub struct Documents {
    pub state: DocumentsState,
    pub why: Option<String>,
}

enum Found {
    Missing,
    Good(Docs),
    Broken(String),
    Unreadable(String),
}

fn read(path: &Path) -> Found {
    let at = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_or_else(|e| Found::Broken(at(&e)), Found::Good),
        Err(e) if e.kind() == ErrorKind::NotFound => Found::Missing,
        Err(e) => Found::Unreadable(at(&e)),
    }
}

/// `docs.json`, its backup, and where each goes when it is broken.
fn files(state: &Path) -> [(PathBuf, PathBuf); 2] {
    ["docs.json", "docs.json.bak"].map(|name| (state.join(name), state.join(format!("{name}.bad"))))
}

/// Reads them back. A broken file is put aside. Until somebody saves again there is no new
/// `docs.json`, so the next core that starts says the same of them.
pub fn load(state: &Path) -> (Docs, Documents) {
    let [(file, file_aside), (backup, backup_aside)] = files(state);
    let not_ok = |state, why| Documents { state, why: Some(why) };
    let unreadable = |why| (Docs::new(), not_ok(DocumentsState::Unreadable, why));
    let (found, before) = (read(&file), read(&backup));
    let mut why = match (&found, &before) {
        (Found::Unreadable(why), _) | (Found::Broken(_) | Found::Missing, Found::Unreadable(why)) => {
            return unreadable(why.clone());
        }
        (Found::Broken(why), _) | (Found::Missing, Found::Broken(why)) => why.clone(),
        _ => format!("{} is gone", file.display()),
    };
    let docs = match (found, before) {
        (Found::Good(docs), _) => return (docs, Documents::default()),
        (Found::Missing, Found::Missing) if !file_aside.exists() && !backup_aside.exists() => {
            return Default::default();
        }
        (found, before) => {
            for (at, aside, found) in [(&file, &file_aside, &found), (&backup, &backup_aside, &before)] {
                if matches!(found, Found::Broken(_))
                    && let Err(e) = std::fs::rename(at, aside)
                {
                    return unreadable(format!("{why}; it can't be put aside: {e}"));
                }
            }
            match before {
                Found::Good(docs) => Some(docs),
                _ => None,
            }
        }
    };
    let aside: Vec<_> =
        [file_aside, backup_aside].iter().filter(|p| p.exists()).map(|p| p.display().to_string()).collect();
    if !aside.is_empty() {
        why = format!("{why}; put aside: {}", aside.join(", "));
    }
    match docs {
        Some(docs) => (docs, not_ok(DocumentsState::Recovered, why)),
        None => (Docs::new(), not_ok(DocumentsState::Lost, why)),
    }
}

/// Saves them, keeping what was saved before as the backup.
pub fn save(state: &Path, docs: &Docs) -> io::Result<()> {
    let [(file, _), (backup, _)] = files(state);
    // It stays in place meanwhile: at no moment is there neither.
    let old = state.join("docs.json.old");
    let _ = std::fs::remove_file(&old);
    let kept = std::fs::hard_link(&file, &old).or_else(|e| match e.kind() {
        ErrorKind::NotFound => Err(e),
        _ => std::fs::copy(&file, &old).map(drop), // a file system without links
    });
    match kept.and_then(|()| std::fs::rename(&old, &backup)) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            let text = format_args!("cannot keep a backup of the documents: {e}");
            crate::logs::failing("documents", crate::logs::Level::Error, text);
        }
        _ => drop(crate::logs::ended("documents")),
    }
    write_atomic(&file, &serde_json::to_vec(docs).expect("documents serialize"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_cannot_be_read_is_never_moved_or_taken_for_nothing() {
        let state = crate::test_tmp().join(format!("apc-documents-{}", crate::platform::random_hex()));
        let [(file, aside), (backup, _)] = files(&state);
        std::fs::create_dir_all(&backup).unwrap(); // a folder can't be read as a file
        assert_eq!(load(&state).1.state, DocumentsState::Unreadable, "only the backup, and it may be good");
        std::fs::write(&file, "{broken").unwrap();
        assert_eq!(load(&state).1.state, DocumentsState::Unreadable);
        assert!(file.exists() && !aside.exists());
        std::fs::write(&file, r#"{"app":{"value":1,"version":3}}"#).unwrap();
        let (docs, documents) = load(&state);
        assert_eq!((docs["app"].version, documents.state), (3, DocumentsState::Ok), "it needs no backup");
        std::fs::remove_dir(&backup).unwrap();
        std::fs::remove_file(&file).unwrap();
        assert_eq!(load(&state).1.state, DocumentsState::Ok, "nothing was ever saved");
        std::fs::remove_dir_all(state).unwrap();
    }
}
