//! `file.list` and `file.stat`: what is in a folder, and what a path is.

use super::*;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

#[derive(clap::Args, Serialize, Deserialize, JsonSchema)]
#[command(mut_arg("path", |path| path.required(false).default_value(".")
    .help("The folder (default: where apc runs; with --on, that machine's home; '~' in quotes: its home)")))]
pub struct FileListParams {
    #[command(flatten)]
    #[serde(flatten)]
    pub at: FileAt,
    /// At most this many entries, the first in order (default 1000; 1 to 10,000).
    #[arg(long)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

#[derive(Serialize, JsonSchema)]
pub struct FileListResult {
    /// The folder, absolute.
    pub path: String,
    /// Folders first, then by name (by Unicode code point, on every system).
    pub entries: Vec<FileEntry>,
    /// There are more than were given: past `limit`, or past 8 MB of JSON.
    pub truncated: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct FileEntry {
    pub name: String,
    /// The name is no valid text: U+FFFD stands for what isn't, so it is no path.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unreadable: bool,
    #[serde(flatten)]
    pub facts: FileFacts,
}

#[derive(Serialize, JsonSchema)]
pub struct FileStatResult {
    /// The path, absolute.
    pub path: String,
    /// Something is there, be it a link that leads nowhere.
    pub exists: bool,
    #[serde(flatten)]
    pub facts: FileFacts,
}

/// What the system says about a path itself, not what a link leads to. What it
/// doesn't say, or doesn't let core see, is left out.
#[derive(Serialize, JsonSchema, Default)]
pub struct FileFacts {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<FileKind>,
    /// In bytes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// When it last changed (ms since the epoch).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modified_ms: Option<u64>,
    /// Where a link says it leads, as it is written there; left out when that is no valid text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// What a link leads to in the end.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_kind: Option<TargetKind>,
}

#[derive(Serialize, JsonSchema, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    File,
    Folder,
    Link,
    /// A pipe, a socket, a device.
    Other,
}

#[derive(Serialize, JsonSchema, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    File,
    Folder,
    Other,
    /// Nothing is there.
    Missing,
    /// Core may not look, or the links go in a circle.
    Unknown,
}

/// A folder on a network that is gone may never answer.
const PATIENCE: Duration = Duration::from_secs(10);
/// Looks at once. One that is stuck keeps its place until the system lets go of it.
const PLACES: usize = 4;
static LOOKS: Semaphore = Semaphore::const_new(PLACES);

/// `look` on a thread of its own, given up on after `patience`, the wait for a place included.
/// It can't be stopped, so it must neither use up the threads other calls share nor hold up core's end.
async fn within<T: Send + 'static>(
    patience: Duration,
    path: &str,
    look: impl FnOnce() -> Result<T, RpcError> + Send + 'static,
) -> Result<T, RpcError> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let looked = async {
        let place = LOOKS.acquire().await.expect("never closed");
        std::thread::spawn(move || {
            let _place = place;
            let _ = tx.send(look());
        });
        rx.await.unwrap_or_else(|_| Err(RpcError::internal("looking at it failed")))
    };
    tokio::time::timeout(patience, looked).await.unwrap_or_else(|_| {
        Err(RpcError::new(
            "unavailable",
            format!("{path} didn't answer within {} s", patience.as_secs()),
            "a network drive that is gone can hold it up, also one that other calls look at",
        ))
    })
}

pub(super) async fn file_list(core: Ctx<'_>, p: FileListParams) -> Result<FileListResult, RpcError> {
    let (path, afar) = (p.at.path.clone(), from_afar(core));
    within(PATIENCE, &path, move || crate::files::list(p, afar)).await
}

pub(super) async fn file_stat(core: Ctx<'_>, p: FileAt) -> Result<FileStatResult, RpcError> {
    let (path, afar) = (p.path.clone(), from_afar(core));
    within(PATIENCE, &path, move || crate::files::stat(p, afar)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stuck_looks_keep_their_places_and_hold_up_neither_other_calls_nor_the_end() {
        let runtime = || tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let (core, soon) = (runtime(), Duration::from_millis(50));
        let mut release = Vec::new();
        for _ in 0..PLACES {
            let (tx, held) = std::sync::mpsc::channel::<()>();
            release.push(tx);
            let stuck = core.block_on(within(soon, "/dead", move || Ok(held.recv().is_ok())));
            let e = stuck.unwrap_err();
            assert_eq!((e.kind.as_str(), e.message.contains("/dead")), ("unavailable", true), "{e:?}");
        }
        let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mark = ran.clone();
        let full = within(soon, "/fine", move || Ok(mark.swap(true, std::sync::atomic::Ordering::SeqCst)));
        assert_eq!(core.block_on(full).unwrap_err().kind, "unavailable", "every place is taken");
        assert!(!ran.load(std::sync::atomic::Ordering::SeqCst), "it never began");
        assert_eq!(core.block_on(blocking(|| Ok(1))), Ok(1), "other calls have their own threads");
        drop(core); // returns, though four are stuck
        release.clear();
        assert_eq!(runtime().block_on(within(PATIENCE, "/fine", || Ok(2))), Ok(2), "their places are free again");
    }
}
