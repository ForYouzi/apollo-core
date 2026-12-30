//! `file.read`, `file.write`, `file.edit`: an agent's hands on files on the
//! machine that has them, whatever harness it runs in. `file.list` and
//! `file.stat`: what is there.

use crate::api::{Edit, FileAt, FileEditParams, FileReadParams, FileReadResult, FileResult, FileWriteParams};
use crate::api::{FileEntry, FileFacts, FileKind, FileListParams, FileListResult, FileStatResult, TargetKind};
use crate::rpc::RpcError;
use std::io::ErrorKind::{AlreadyExists, InvalidFilename, NotADirectory, NotFound, PermissionDenied};
use std::path::{Path, PathBuf};

/// Raw bytes one read gives or one write takes (inline in one message).
pub const MAX_BYTES: usize = 8 << 20;
/// Files read whole for read and edit.
const MAX_FILE: u64 = 64 << 20;
/// Entries one list gives, without `limit` and at most.
const ENTRIES: usize = 1000;
const MAX_ENTRIES: usize = 10_000;
/// How often an edit starts again when the file changed under it.
const EDIT_TRIES: usize = 5;

pub fn read(p: FileReadParams, from_afar: bool) -> Result<FileReadResult, RpcError> {
    let path = resolve(&p.at, from_afar)?;
    let text = text_of(&path)?;
    lines(&text, p.offset.unwrap_or(1), p.limit.unwrap_or(usize::MAX), MAX_BYTES)
}

pub fn write(p: FileWriteParams, from_afar: bool) -> Result<FileResult, RpcError> {
    let decode = |what: &str, data: &str| {
        crate::put::decode(data).ok_or_else(|| RpcError::invalid_params(format!("{what} is not base64")))
    };
    let bytes = decode("data", &p.data)?;
    if bytes.len() > MAX_BYTES {
        return Err(RpcError::invalid_params(format!("at most {} MB per write", MAX_BYTES >> 20)));
    }
    let old = p.replaces.as_deref().map(|old| decode("replaces", old)).transpose()?;
    let only = match (p.create, &old) {
        (true, Some(_)) => return Err(RpcError::invalid_params("create or replaces, not both")),
        (true, None) => Only::New,
        (false, Some(old)) => Only::Still(old),
        (false, None) => Only::Any,
    };
    swap_in(&resolve(&p.at, from_afar)?, &bytes, only)
}

pub fn edit(p: FileEditParams, from_afar: bool) -> Result<FileResult, RpcError> {
    let path = resolve(&p.at, from_afar)?;
    let mut tries = 0..EDIT_TRIES;
    loop {
        let text = text_of(&path)?;
        let edited = apply(&text, &p.edits)?;
        match swap_in(&path, edited.as_bytes(), Only::Still(text.as_bytes())) {
            Err(e) if e.kind == "conflict" && tries.next().is_some() => {}
            done => return done,
        }
    }
}

pub fn list(p: FileListParams, from_afar: bool) -> Result<FileListResult, RpcError> {
    let limit = p.limit.unwrap_or(ENTRIES);
    if !(1..=MAX_ENTRIES).contains(&limit) {
        return Err(RpcError::invalid_params(format!("limit must be 1 to {MAX_ENTRIES}, not {limit}")));
    }
    let path = resolve_home(&p.at, from_afar)?;
    list_folder(&path, limit, MAX_BYTES)
}

/// At most `limit` entries of a folder. The whole result has at most `max` bytes as JSON
/// (unless its path alone has more), so a reply always fits in a frame.
fn list_folder(path: &Path, limit: usize, max: usize) -> Result<FileListResult, RpcError> {
    if !std::fs::metadata(path).map_err(|e| not_seen(path, e))?.is_dir() {
        return Err(RpcError::invalid_params(format!("{} is not a folder", path.display())));
    }
    // The first in order, whatever order the system gives them in; only those are looked at.
    let mut first = std::collections::BinaryHeap::new();
    let mut truncated = false;
    for entry in std::fs::read_dir(path).map_err(|e| not_seen(path, e))? {
        let entry = entry.map_err(|e| not_seen(path, e))?;
        let kind = entry.file_type().ok().map(kind_of);
        let name = entry.file_name();
        first.push((kind != Some(FileKind::Folder), name.to_string_lossy().into_owned(), name, kind));
        if first.len() > limit {
            first.pop();
            truncated = true;
        }
    }
    let mut result = FileListResult { path: tidy(path), entries: Vec::new(), truncated: false };
    let mut size = json_len(&result); // `false` is longer than `true`
    result.truncated = truncated;
    for (_, _, name, kind) in first.into_sorted_vec() {
        let mut facts = facts(&path.join(&name)).unwrap_or_default();
        facts.kind = facts.kind.or(kind);
        let entry = entry(&name, facts);
        size += json_len(&entry) + usize::from(!result.entries.is_empty()); // and its comma
        if size > max {
            result.truncated = true;
            break;
        }
        result.entries.push(entry);
    }
    Ok(result)
}

fn json_len(part: &impl serde::Serialize) -> usize {
    serde_json::to_vec(part).map_or(0, |json| json.len())
}

fn entry(name: &std::ffi::OsStr, facts: FileFacts) -> FileEntry {
    FileEntry { name: name.to_string_lossy().into_owned(), unreadable: name.to_str().is_none(), facts }
}

pub fn stat(at: FileAt, from_afar: bool) -> Result<FileStatResult, RpcError> {
    let path = resolve_home(&at, from_afar)?;
    let facts = match facts(&path) {
        Ok(facts) => Some(facts),
        // No system has a file of a name it can't have.
        Err(e) if matches!(e.kind(), NotFound | NotADirectory | InvalidFilename) => None,
        Err(e) => return Err(not_seen(&path, e)),
    };
    let exists = facts.is_some();
    Ok(FileStatResult { path: tidy(&path), exists, facts: facts.unwrap_or_default() })
}

/// A look at the path itself, and at where it leads when it is a link.
fn facts(path: &Path) -> std::io::Result<FileFacts> {
    let m = std::fs::symlink_metadata(path)?;
    let kind = kind_of(m.file_type());
    let modified = m.modified().ok().and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok());
    let mut facts = FileFacts {
        kind: Some(kind),
        size: Some(m.len()),
        modified_ms: modified.map(|since| since.as_millis() as u64),
        ..Default::default()
    };
    if kind == FileKind::Link {
        facts.to = std::fs::read_link(path).ok().and_then(|to| to.into_os_string().into_string().ok());
        facts.to_kind = Some(match std::fs::metadata(path).map(|m| kind_of(m.file_type())) {
            Ok(FileKind::File) => TargetKind::File,
            Ok(FileKind::Folder) => TargetKind::Folder,
            Ok(FileKind::Link | FileKind::Other) => TargetKind::Other,
            Err(e) if matches!(e.kind(), NotFound | NotADirectory) => TargetKind::Missing,
            Err(_) => TargetKind::Unknown,
        });
    }
    Ok(facts)
}

fn kind_of(kind: std::fs::FileType) -> FileKind {
    match (kind.is_symlink(), kind.is_dir(), kind.is_file()) {
        (true, ..) => FileKind::Link,
        (_, true, _) => FileKind::Folder,
        (_, _, true) => FileKind::File,
        _ => FileKind::Other,
    }
}

fn not_seen(path: &Path, e: std::io::Error) -> RpcError {
    match e.kind() {
        PermissionDenied => RpcError::new("denied", format!("not allowed to look at {}", path.display()), ""),
        NotFound | NotADirectory => {
            RpcError::new("not_found", format!("no folder {}", path.display()), "check the path, or apc file ls")
        }
        _ => io(path, e),
    }
}

/// What follows the home folder in `~` and `~/...`, as it was given.
pub(crate) fn below_home(path: &str) -> Option<&str> {
    let rest = path.strip_prefix('~')?;
    (rest.is_empty() || rest.starts_with(std::path::is_separator)).then_some(rest)
}

/// Like `resolve`, but `~` and `~/...` are this machine's home folder.
fn resolve_home(at: &FileAt, from_afar: bool) -> Result<PathBuf, RpcError> {
    let from_home = |path: &str| match below_home(path) {
        Some("") => crate::platform::home(),
        Some(rest) => {
            let rest = rest.trim_start_matches(std::path::is_separator);
            Ok(Path::new(&crate::platform::home()?).join(rest).display().to_string())
        }
        None => Ok(path.to_string()),
    };
    let cwd = at.cwd.as_deref().map(from_home).transpose()?;
    resolve(&FileAt { path: from_home(&at.path)?, on: None, cwd }, from_afar)
}

/// A path to show: without `.` in it or a separator at its end, which the system did get to see.
fn tidy(path: &Path) -> String {
    path.components().collect::<PathBuf>().display().to_string()
}

/// Relative paths start at `cwd`, as exec's programs do.
fn resolve(at: &FileAt, from_afar: bool) -> Result<PathBuf, RpcError> {
    at.cwd.as_deref().into_iter().chain([at.path.as_str()]).try_for_each(crate::exec::of_a_drive)?;
    Ok(Path::new(&crate::exec::folder(at.cwd.as_deref(), from_afar)?).join(&at.path))
}

fn io(path: &Path, e: std::io::Error) -> RpcError {
    match e.kind() {
        std::io::ErrorKind::NotFound => {
            RpcError::new("not_found", format!("no file {}", path.display()), "check the path, or apc exec ls")
        }
        _ => RpcError::new("io", format!("{}: {e}", path.display()), ""),
    }
}

/// A regular file's text: a pipe or device could block or never end.
fn text_of(path: &Path) -> Result<String, RpcError> {
    use std::io::Read;
    // Checked before opening: opening a pipe already waits for a writer.
    if !std::fs::metadata(path).map_err(|e| io(path, e))?.is_file() {
        return Err(RpcError::invalid_params(format!("{} is not a regular file", path.display())));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .map_err(|e| io(path, e))?
        .take(MAX_FILE + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| io(path, e))?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(RpcError::invalid_params(format!("{} is over {} MB", path.display(), MAX_FILE >> 20)));
    }
    String::from_utf8(bytes).map_err(|_| {
        RpcError::new("not_text", format!("{} is not UTF-8 text", path.display()), "for bytes: apc exec cat")
    })
}

/// Lines `first..` of `text`, at most `limit` of them and `max` bytes as
/// JSON (whole lines; a control character takes six), so a reply always
/// fits in a frame.
fn lines(text: &str, first: usize, limit: usize, max: usize) -> Result<FileReadResult, RpcError> {
    let total = text.split_inclusive('\n').count();
    if first == 0 || (first > total && first > 1) {
        return Err(RpcError::invalid_params(format!("offset {first}: the file has {total} lines")));
    }
    let json_len =
        |line: &str| line.len() + 5 * line.bytes().filter(|b| *b < 0x20 || *b == b'"' || *b == b'\\').count();
    let (mut out, mut size) = (String::new(), 0);
    for line in text.split_inclusive('\n').skip(first - 1).take(limit) {
        size += json_len(line);
        if size > max {
            break;
        }
        out.push_str(line);
    }
    let given = out.split_inclusive('\n').count();
    if given == 0 && limit > 0 && first <= total {
        return Err(RpcError::invalid_params(format!("line {first} is over {} MB", max >> 20)));
    }
    Ok(FileReadResult { text: out, first, last: first + given - 1, lines: total })
}

/// All edits, each found exactly once in `text` as it is, or none.
fn apply(text: &str, edits: &[Edit]) -> Result<String, RpcError> {
    if edits.is_empty() {
        return Err(RpcError::invalid_params("no edits"));
    }
    let which = |i: usize| if edits.len() == 1 { "the old text".to_string() } else { format!("edit {}", i + 1) };
    let failed = |message: String, hint: &str| RpcError::new("edit_failed", message, hint);
    let mut spans = Vec::new();
    for (i, e) in edits.iter().enumerate() {
        if e.old.is_empty() {
            return Err(RpcError::invalid_params(format!("{}: old is empty", which(i))));
        }
        match found(text, &e.old) {
            (_, 0) => return Err(failed(format!("{} is not in the file", which(i)), "read it again: exact text")),
            (at, 1) => spans.push((at, at + e.old.len(), i)),
            (_, n) => return Err(failed(format!("{} is in the file {n} times", which(i)), "add lines around it")),
        }
    }
    spans.sort();
    if let Some(w) = spans.windows(2).find(|w| w[1].0 < w[0].1) {
        return Err(failed(format!("edits {} and {} overlap", w[0].2 + 1, w[1].2 + 1), "make them one edit"));
    }
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    for (start, end, i) in spans {
        out.push_str(&text[done..start]);
        out.push_str(&edits[i].new);
        done = end;
    }
    out.push_str(&text[done..]);
    Ok(out)
}

/// Where `old` first starts in `text`, and how often it is there, overlapping
/// finds too (`aa` is twice in `aaa`).
fn found(text: &str, old: &str) -> (usize, usize) {
    let step = old.chars().next().map_or(1, char::len_utf8);
    let (mut first, mut n, mut from) = (0, 0, 0);
    while let Some(at) = text[from..].find(old) {
        if n == 0 {
            first = from + at;
        }
        n += 1;
        from += at + step;
    }
    (first, n)
}

/// The file a write lands in: through symlinks, even to a target not there yet.
fn through_links(path: &Path) -> PathBuf {
    let mut path = path.to_path_buf();
    for _ in 0..40 {
        match std::fs::read_link(&path) {
            Ok(to) => path = path.parent().map_or(to.clone(), |dir| dir.join(&to)),
            Err(_) => break,
        }
    }
    path
}

/// What has to be there for a write.
enum Only<'a> {
    Any,
    New,
    Still(&'a [u8]),
}

/// Puts `tmp` in the place of `path`; false: something else is there than `only` says.
fn place(tmp: &Path, path: &Path, only: Only) -> std::io::Result<bool> {
    // Of two writers that ask here for the same file, one is refused.
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    match only {
        Only::Any => {}
        // Unlike a rename, a link never replaces what is there.
        Only::New => match std::fs::hard_link(tmp, path) {
            Ok(()) => {
                let _ = std::fs::remove_file(tmp);
                return Ok(true);
            }
            Err(e) if e.kind() == AlreadyExists => return Ok(false),
            Err(_) if std::fs::symlink_metadata(path).is_ok() => return Ok(false),
            Err(_) => {} // a file system without links
        },
        Only::Still(old) => match std::fs::read(path) {
            Ok(now) if now == old => {}
            Ok(_) => return Ok(false),
            Err(e) if e.kind() == NotFound => return Ok(false),
            Err(e) => return Err(e),
        },
    }
    std::fs::rename(tmp, path).map(|()| true)
}

/// Writes beside the file and renames it in: a reader sees old or new, never
/// half. Through a symlink to its target; an existing file keeps its mode.
fn swap_in(path: &Path, bytes: &[u8], only: Only) -> Result<FileResult, RpcError> {
    let path = through_links(path);
    let dir = path.parent().ok_or_else(|| RpcError::invalid_params("a file, not a folder"))?;
    std::fs::create_dir_all(dir).map_err(|e| io(dir, e))?;
    let name = path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
    let tmp = dir.join(format!(".{name}.{}.apc", crate::platform::random_hex()));
    let mode = std::fs::metadata(&path).ok().map(|m| m.permissions());
    let mut new = std::fs::OpenOptions::new();
    new.write(true).create_new(true);
    // Others never see the new content before it has the old file's mode.
    #[cfg(unix)]
    if mode.is_some() {
        std::os::unix::fs::OpenOptionsExt::mode(&mut new, 0o600);
    }
    let written = new
        .open(&tmp)
        .and_then(|mut f| std::io::Write::write_all(&mut f, bytes))
        .and_then(|()| mode.map_or(Ok(()), |m| std::fs::set_permissions(&tmp, m)))
        .and_then(|()| place(&tmp, &path, only));
    if !matches!(written, Ok(true)) {
        let _ = std::fs::remove_file(&tmp);
    }
    if !written.map_err(|e| io(&path, e))? {
        let message = format!("{} is not as expected: somebody else wrote it", path.display());
        return Err(RpcError::new("conflict", message, "nothing was written: read it again"));
    }
    Ok(FileResult { path: path.display().to_string(), bytes: bytes.len() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edits(pairs: &[(&str, &str)]) -> Vec<Edit> {
        pairs.iter().map(|(old, new)| Edit { old: old.to_string(), new: new.to_string() }).collect()
    }

    #[test]
    fn of_many_writers_at_once_none_undoes_what_another_wrote() {
        let dir = crate::test_tmp().join(format!("apc-files-{}", crate::platform::random_hex()));
        std::fs::create_dir_all(&dir).unwrap();
        let at = |name: &str| dir.join(name);
        std::fs::write(at("edited"), "end").unwrap();
        let made = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|s| {
            for n in 0..4 {
                let (at, made) = (&at, &made);
                s.spawn(move || {
                    if swap_in(&at("new"), n.to_string().as_bytes(), Only::New).is_ok() {
                        made.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                    for line in 0..20 {
                        loop {
                            let old = std::fs::read_to_string(at("edited")).unwrap();
                            let new = format!("{n}:{line}\n{old}");
                            match swap_in(&at("edited"), new.as_bytes(), Only::Still(old.as_bytes())) {
                                Ok(_) => break,
                                Err(e) => assert_eq!(e.kind, "conflict"),
                            }
                        }
                    }
                });
            }
        });
        assert_eq!(made.into_inner(), 1);
        let edited = std::fs::read_to_string(at("edited")).unwrap();
        assert_eq!(edited.lines().collect::<std::collections::HashSet<_>>().len(), 81);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "nothing is left beside them");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn edits_each_match_once_in_the_original_and_never_overlap() {
        let text = "a b c\nd b e\n";
        assert_eq!(apply(text, &edits(&[("a", "A"), ("e\n", "E\n")])).unwrap(), "A b c\nd b E\n");
        assert_eq!(apply(text, &edits(&[("a", "b"), ("b c", "x")])).unwrap(), "b x\nd b e\n", "matched as it was");
        assert_eq!(apply("aaa", &edits(&[("aa", "X")])).unwrap_err().message, "the old text is in the file 2 times");
        let kind = |pairs: &[(&str, &str)]| {
            let e = apply(text, &edits(pairs)).unwrap_err();
            (e.kind, e.message)
        };
        assert_eq!(kind(&[("z", "")]), ("edit_failed".into(), "the old text is not in the file".into()));
        assert_eq!(kind(&[("a", "A"), (" b ", "")]), ("edit_failed".into(), "edit 2 is in the file 2 times".into()));
        assert_eq!(kind(&[("a b", ""), ("b c", "")]), ("edit_failed".into(), "edits 1 and 2 overlap".into()));
        assert_eq!(kind(&[("", "x")]).0, "invalid_params");
    }

    #[test]
    fn reads_give_whole_lines_from_an_offset_within_a_byte_cap() {
        let r = lines("1\n2\n3\n4", 2, 2, 100).unwrap();
        assert_eq!((r.text.as_str(), r.first, r.last, r.lines), ("2\n3\n", 2, 3, 4));
        let r = lines("1\n2\n3\n4", 1, usize::MAX, 15).unwrap();
        assert_eq!((r.text.as_str(), r.last), ("1\n2\n", 2), "cut at a line");
        let r = lines("1\n\u{1}\n", 1, usize::MAX, 9).unwrap();
        assert_eq!(r.text, "1\n", "its JSON size counts: \\u0001\\n is 12 bytes");
        assert_eq!(lines("\u{1}\u{1}\n", 1, usize::MAX, 9).err().map(|e| e.kind), Some("invalid_params".into()));
        let r = lines("", 1, usize::MAX, 100).unwrap();
        assert_eq!((r.text.as_str(), r.first, r.last, r.lines), ("", 1, 0, 0));
        assert_eq!(lines("1\n", 3, 1, 100).err().map(|e| e.kind), Some("invalid_params".into()));
    }

    #[cfg(unix)] // macOS takes no such file, so its name is made up here
    #[test]
    fn a_name_that_is_no_text_is_marked_unreadable() {
        use std::os::unix::ffi::OsStrExt;
        let entry = |name: &[u8]| entry(std::ffi::OsStr::from_bytes(name), FileFacts::default());
        assert_eq!((entry(b"a\xff").name.as_str(), entry(b"a\xff").unreadable), ("a\u{fffd}", true));
        assert_eq!((entry(b"a").name.as_str(), entry(b"a").unreadable), ("a", false));
    }

    #[cfg(windows)]
    #[test]
    fn a_path_of_a_drive_without_its_root_is_refused_not_taken_from_cores_folder() {
        let kind = |path: &str, cwd: Option<&str>| {
            let at = FileAt { path: path.into(), on: None, cwd: cwd.map(String::from) };
            [resolve(&at, false), resolve_home(&at, true)].map(|r| r.err().map(|e| e.kind))
        };
        let refused = || Some("invalid_params".to_string());
        assert_eq!(kind("C:work", None), [refused(), refused()]);
        assert_eq!(kind("x", Some("C:work")), [refused(), refused()]);
        assert_eq!(kind(r"C:\work", None), [None, None]);
        assert!(crate::exec::folder(Some("C:work"), true).is_err() && crate::exec::folder(Some("work"), true).is_ok());
    }

    /// Also on Windows, where tests/files.rs doesn't run.
    #[test]
    fn a_list_gives_the_first_entries_in_order_and_what_they_are() {
        // With its drive on Windows: a path without one is not absolute there.
        let dir = crate::test_tmp().join(format!("apc-list-{}", crate::platform::random_hex()));
        let dir = std::path::absolute(dir).unwrap();
        for folder in ["b", "Z", "a"] {
            std::fs::create_dir_all(dir.join(folder)).unwrap();
        }
        for file in ["z.txt", "A.txt", "\u{e9}.txt"] {
            std::fs::write(dir.join(file), "12345").unwrap();
        }
        let names = |limit: usize, max: usize| {
            let list = list_folder(&dir, limit, max).unwrap();
            (list.entries.into_iter().map(|e| e.name).collect::<Vec<_>>(), list.truncated)
        };
        let all = ["Z", "a", "b", "A.txt", "z.txt", "\u{e9}.txt"];
        assert_eq!(names(6, MAX_BYTES), (all.map(String::from).to_vec(), false));
        assert_eq!(names(4, MAX_BYTES), (all[..4].iter().map(|n| n.to_string()).collect(), true));
        let whole = |max: usize| serde_json::to_vec(&list_folder(&dir, 6, max).unwrap()).unwrap().len();
        let all_of_it = whole(MAX_BYTES);
        assert_eq!(names(6, all_of_it).0.len(), 6, "all of it just fits");
        assert_eq!(names(6, all_of_it - 1).0.len(), 5);
        assert!((150 + dir.as_os_str().len()..all_of_it).all(|max| whole(max) <= max), "path and brackets count");

        let entry = &list_folder(&dir, 6, MAX_BYTES).unwrap().entries[3].facts;
        assert_eq!((entry.kind, entry.size, entry.modified_ms.is_some()), (Some(FileKind::File), Some(5), true));
        let kind = |path: &Path| list_folder(path, 1, MAX_BYTES).err().map(|e| e.kind);
        assert_eq!(kind(&dir.join("A.txt")).as_deref(), Some("invalid_params"));
        assert_eq!(kind(&dir.join("gone")).as_deref(), Some("not_found"));
        assert_eq!(kind(&dir.join("A.txt/below")).as_deref(), Some("not_found"));

        let at = |path: &str| FileAt { path: path.into(), on: None, cwd: Some(dir.display().to_string()) };
        let there = |path: &str| stat(at(path), false).map(|s| s.exists).unwrap();
        assert_eq!(
            (there("A.txt"), there("gone"), there("gone/below"), there("A.txt/below")),
            (true, false, false, false)
        );
        let home = crate::platform::home().unwrap();
        assert_eq!(resolve_home(&at("~"), false).unwrap(), Path::new(&home));
        assert_eq!(
            resolve_home(&at("~/x/./y/"), false).unwrap().as_os_str(),
            Path::new(&home).join("x/./y/").as_os_str()
        );
        assert_eq!(tidy(&resolve_home(&at("~/x/./y/"), false).unwrap()), tidy(&Path::new(&home).join("x").join("y")));
        assert_eq!(resolve_home(&at("~x"), false).unwrap(), dir.join("~x"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
