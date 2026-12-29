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

/// Why they were recovered. It counts while `docs.json` is as it was put back from the backup:
/// until somebody saves, be it a core that doesn't know this file.
fn mark(state: &Path) -> PathBuf {
    state.join("docs.json.recovered")
}

/// Reads them back. A broken file is put aside, and the backup takes its place at once: an older
/// core reads nothing else. After a loss there is no `docs.json` until somebody saves.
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
        (Found::Good(docs), _) => {
            let marked = std::fs::read_to_string(mark(state)).ok();
            let as_put_back = |_: &String| std::fs::read(&file).ok() == std::fs::read(&backup).ok();
            let why = marked.filter(as_put_back);
            return (docs, why.map_or_else(Documents::default, |why| not_ok(DocumentsState::Recovered, why)));
        }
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
        Some(docs) => {
            let put_back = std::fs::read(&backup).and_then(|bytes| {
                write_atomic(&mark(state), why.as_bytes()).and_then(|()| write_atomic(&file, &bytes))
            });
            if let Err(e) = put_back {
                crate::logs::error!("cannot put the documents back in {}: {e}", file.display());
            }
            (docs, not_ok(DocumentsState::Recovered, why))
        }
        None => (Docs::new(), not_ok(DocumentsState::Lost, why)),
    }
}

pub fn serialized(docs: &Docs) -> Vec<u8> {
    serde_json::to_vec(docs).expect("documents serialize")
}

/// Whether `docs.json` can still be read, or is gone. Else a save would replace what nobody sees.
pub fn readable(state: &Path) -> Result<(), String> {
    let [(file, _), _] = files(state);
    match std::fs::File::open(&file).and_then(|mut open| io::Read::read(&mut open, &mut [0])) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(format!("{}: {e}", file.display())),
        _ => Ok(()),
    }
}

/// Saves them. `before`: what core last saved or read well, the backup from now on; None if that
/// was nothing. What is on the disk may have been broken since, so it is never copied.
pub fn save(state: &Path, before: Option<&[u8]>, docs: &Docs) -> io::Result<()> {
    let [(file, _), (backup, _)] = files(state);
    if let Some(before) = before {
        write_atomic(&backup, before)
            .map_err(|e| io::Error::new(e.kind(), format!("no backup in {}: {e}", backup.display())))?;
    }
    write_atomic(&file, &serialized(docs))?;
    let _ = std::fs::remove_file(mark(state)); // it counts no more either way
    Ok(())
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

    #[test]
    fn recovered_lasts_until_somebody_saves_whichever_core_that_is() {
        let state = crate::test_tmp().join(format!("apc-documents-{}", crate::platform::random_hex()));
        std::fs::create_dir_all(&state).unwrap();
        let [(file, _), _] = files(&state);
        let docs =
            |version| Docs::from([("app".to_string(), DocGetResult { value: serde_json::Value::Null, version })]);
        save(&state, Some(&serialized(&docs(1))), &docs(2)).unwrap();
        let recover = || {
            std::fs::write(&file, "{broken").unwrap();
            let (docs, documents) = load(&state);
            assert_eq!((docs["app"].version, documents.state), (1, DocumentsState::Recovered));
            assert_eq!(load(&state).1.state, DocumentsState::Recovered, "and the next core says so");
        };
        recover();
        std::fs::write(&file, serialized(&docs(5))).unwrap(); // v0.0.1 saves, and knows no mark
        let (docs5, documents) = load(&state);
        assert_eq!((docs5["app"].version, documents.state), (5, DocumentsState::Ok));
        recover();
        save(&state, Some(&serialized(&docs(1))), &docs(2)).unwrap();
        assert_eq!(load(&state).1.state, DocumentsState::Ok);
        // A save that ended after the backup leaves two files that are the same, and nothing was lost.
        std::fs::copy(&file, files(&state)[1].0.clone()).unwrap();
        assert_eq!(load(&state).1.state, DocumentsState::Ok);
        std::fs::remove_dir_all(state).unwrap();
    }
}
