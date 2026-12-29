//! The independently signed core bundle. Installation never downloads on startup.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const EXECUTABLE: &str = "Contents/MacOS/apc";
const REQUIREMENT: &str = "=identifier \"io.github.foryouzi.apollo-core\"";
const LSREGISTER: &str =
    "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister";

fn bundle(exe: &Path) -> Option<&Path> {
    let root = exe.parent()?.parent()?.parent()?;
    (exe.strip_prefix(root).ok()? == Path::new(EXECUTABLE) && root.file_name()? == "Apollo Core.app").then_some(root)
}

fn checked(program: &str, args: &[&std::ffi::OsStr]) -> io::Result<()> {
    let out = Command::new(program).args(args).output()?;
    if out.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("{program}: {}", String::from_utf8_lossy(&out.stderr))))
    }
}

/// Whole, and ours by its identifier. Builds are signed ad hoc, so what a download is comes from its checksum.
pub fn verify(path: &Path) -> io::Result<()> {
    checked(
        "/usr/bin/codesign",
        &["--verify".as_ref(), "--strict".as_ref(), "-R".as_ref(), REQUIREMENT.as_ref(), path.as_os_str()],
    )
}

struct Link {
    dest: PathBuf,
    staged: PathBuf,
    backup: PathBuf,
    existed: bool,
    published: bool,
}

impl Link {
    fn stage(target: &Path, dest: &Path) -> io::Result<Option<Self>> {
        if std::fs::read_link(dest).ok().as_deref() == Some(target) {
            return Ok(None);
        }
        let link = Self {
            dest: dest.to_path_buf(),
            staged: dest.with_file_name(format!(".apc-link-{}", super::random_hex())),
            backup: dest.with_file_name(format!(".apc-backup-{}", super::random_hex())),
            existed: dest.symlink_metadata().is_ok(),
            published: false,
        };
        std::os::unix::fs::symlink(target, &link.staged)?;
        if link.existed {
            std::fs::hard_link(dest, &link.backup)?;
        }
        Ok(Some(link))
    }

    fn publish(&mut self) -> io::Result<()> {
        std::fs::rename(&self.staged, &self.dest)?;
        self.published = true;
        Ok(())
    }

    fn rollback(&self) -> io::Result<()> {
        if !self.published {
            return Ok(());
        }
        if self.existed { std::fs::rename(&self.backup, &self.dest) } else { std::fs::remove_file(&self.dest) }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.staged);
        let _ = std::fs::remove_file(&self.backup);
    }
}

pub fn bundle_destination(dest: &Path) -> bool {
    (unsafe { libc::geteuid() != 0 }) && std::env::var_os("HOME").is_some_and(|home| dest.starts_with(home))
}

fn executable_is_gone(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::ESRCH) | Some(libc::ENOENT))
}

fn live_executables() -> io::Result<Vec<PathBuf>> {
    use std::os::unix::ffi::OsStrExt;
    const PROC_ALL_PIDS: u32 = 1; // libproc.h; libc exposes the function but not this selector.
    let bytes = unsafe { libc::proc_listpids(PROC_ALL_PIDS, 0, std::ptr::null_mut(), 0) };
    if bytes <= 0 {
        return Err(io::Error::last_os_error());
    }
    let mut pids = vec![0i32; bytes as usize / 4 + 4096];
    let capacity = (pids.len() * 4) as i32;
    let bytes = unsafe { libc::proc_listpids(PROC_ALL_PIDS, 0, pids.as_mut_ptr().cast(), capacity) };
    if bytes <= 0 || bytes >= capacity {
        return Err(io::Error::other("incomplete process list"));
    }
    pids.truncate(bytes as usize / 4);
    let mut paths = Vec::new();
    for pid in pids.into_iter().filter(|pid| *pid > 0) {
        let mut buf = [0u8; 4096];
        let len = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
        if len <= 0 {
            let error = io::Error::last_os_error();
            // An unlinked executable cannot live in a retained bundle that still exists.
            if executable_is_gone(&error) {
                continue;
            }
            return Err(error); // An unreadable live process means we cannot safely reclaim anything.
        }
        let len = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
        paths.push(PathBuf::from(std::ffi::OsStr::from_bytes(&buf[..len])));
    }
    Ok(paths)
}

fn reclaim(previous: &Path, live: io::Result<Vec<PathBuf>>) -> io::Result<()> {
    let Ok(live) = live else { return Ok(()) };
    for entry in std::fs::read_dir(previous)? {
        let path = entry?.path();
        if path.is_dir() && !path.is_symlink() && !live.iter().any(|exe| exe.starts_with(&path)) {
            std::fs::remove_dir_all(path)?;
        }
    }
    Ok(())
}

fn base_directory(root: &Path) -> &Path {
    let parent = root.parent().unwrap();
    if parent.parent().is_some_and(|p| p.file_name().is_some_and(|n| n == "versions")) {
        parent.parent().unwrap().parent().unwrap()
    } else if parent.file_name().is_some_and(|n| n == "active") {
        parent.parent().unwrap()
    } else {
        parent
    }
}

fn activate(staged: &Path, active: &Path) -> io::Result<()> {
    if !active.exists() {
        return std::fs::rename(staged, active);
    }
    use std::os::unix::ffi::OsStrExt;
    let staged = std::ffi::CString::new(staged.as_os_str().as_bytes())?;
    let active = std::ffi::CString::new(active.as_os_str().as_bytes())?;
    // The old executable's vnode stays reachable in the staging slot. A crash
    // leaves either the old or new active bundle, never a missing active entry.
    if unsafe {
        libc::renameatx_np(libc::AT_FDCWD, staged.as_ptr(), libc::AT_FDCWD, active.as_ptr(), libc::RENAME_SWAP)
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Keep the newest bundle at one physical path. Old live executables remain
/// reachable after an atomic rename into retained storage.
pub fn install(source: &Path, dest: &Path, works: impl Fn(&Path) -> bool) -> io::Result<()> {
    if unsafe { libc::geteuid() } == 0 {
        return Err(io::Error::other("install Apollo Core as your user, not with sudo"));
    }
    if dest.exists()
        && let Some(manager) = crate::client::installed_by_path(dest)
    {
        return Err(io::Error::other(format!(
            "{} belongs to {manager}; update it with its package manager",
            dest.display()
        )));
    }
    if dest.symlink_metadata().is_ok() && !is_apc(dest) {
        return Err(io::Error::other(format!("{} is another program; move it first", dest.display())));
    }
    let source = bundle(source).ok_or_else(|| io::Error::other("source is not a core app bundle"))?;
    verify(source)?;
    let enclosing_app = dest.ancestors().find(|p| p.extension().is_some_and(|e| e == "app"));
    if let Some(app) = enclosing_app {
        if bundle(dest) != Some(app) {
            return Err(io::Error::other("refusing to replace a host application"));
        }
        verify(app)?;
    }
    let home = std::env::var_os("HOME").ok_or_else(|| io::Error::other("HOME is unset"))?;
    let home = PathBuf::from(home);
    let base = if let Some(root) = bundle(dest) {
        base_directory(root).to_path_buf()
    } else {
        home.join(".local/share/apollo-core")
    };
    std::fs::create_dir_all(&base)?;
    let base = base.canonicalize()?;
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(base.join("install.lock"))?;
    if unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&lock), libc::LOCK_EX) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let versions = base.join("versions");
    let current = base.join("current");
    std::fs::create_dir_all(&versions)?;
    let active = base.join("active/Apollo Core.app");
    std::fs::create_dir_all(active.parent().unwrap())?;
    // Keep the installed version even when no core is running. An unreadable
    // process means nothing is reclaimed, rather than risking a live bundle.
    let live = live_executables().and_then(|mut live| {
        if let Ok(path) = current.canonicalize() {
            live.push(path.join(EXECUTABLE));
        }
        live.push(source.join(EXECUTABLE).canonicalize()?);
        if bundle(dest).is_some() {
            live.push(dest.to_path_buf());
        }
        Ok(live)
    });
    let _ = reclaim(&versions, live);
    let mut entries = Vec::new();
    if bundle(dest).is_none() {
        entries.push(dest.to_path_buf());
    } else if dest != active.join(EXECUTABLE) {
        // Links to active survive swaps; links to a retained version move to the new one.
        let mut dirs = vec![home.join(".local/bin")];
        if let Some(dir) = std::env::var_os("APC_INSTALL_DIR") {
            dirs.push(PathBuf::from(dir));
        }
        if let Some(path) = std::env::var_os("PATH") {
            dirs.extend(std::env::split_paths(&path));
        }
        for dir in dirs {
            let entry = dir.join("apc");
            if entry.is_symlink() && entry.canonicalize().ok().as_deref() == Some(dest) && !entries.contains(&entry) {
                entries.push(entry);
            }
        }
    }
    let slot = versions.join(super::random_hex());
    std::fs::create_dir(&slot)?;
    let staged = slot.join("Apollo Core.app");
    let mut activated = false;
    let result = (|| {
        checked("/usr/bin/ditto", &[source.as_os_str(), staged.as_os_str()])?;
        verify(&staged)?;
        if !works(&staged.join(EXECUTABLE)) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut links = Vec::new();
        for (target, entry) in std::iter::once((active.clone(), current.clone()))
            .chain(entries.into_iter().map(|entry| (current.join(EXECUTABLE), entry)))
        {
            if let Some(link) = Link::stage(&target, &entry)? {
                links.push(link);
            }
        }
        let replacing = active.exists();
        activate(&staged, &active)?;
        activated = true;
        for index in 0..links.len() {
            if let Err(error) = links[index].publish() {
                let mut rollback_error = None;
                for link in links[..index].iter().rev() {
                    if let Err(error) = link.rollback() {
                        rollback_error = Some(error);
                    }
                }
                let restored = if replacing { activate(&staged, &active) } else { std::fs::rename(&active, &staged) };
                restored?;
                activated = false;
                return Err(rollback_error.unwrap_or(error));
            }
        }
        Ok(())
    })();
    if !activated {
        let _ = std::fs::remove_dir_all(slot);
    }
    // LaunchServices doesn't find apps in hidden folders by itself. Unknown to
    // it, the first Local Network prompt names `apollo-core` with Apple's generic text.
    if result.is_ok() {
        let _ = Command::new(LSREGISTER).arg("-f").arg(&active).output();
    }
    result
}

fn is_apc(path: &Path) -> bool {
    let says = Command::new(path).arg("--version").stdin(std::process::Stdio::null()).output();
    says.is_ok_and(|out| out.status.success() && out.stdout.starts_with(b"apollo-core "))
}

pub fn core_executable(exe: &Path) -> PathBuf {
    if let Some(root) = bundle(exe) {
        let base = base_directory(root);
        let current = base.join("current").join(EXECUTABLE);
        if current.is_file() && verify(&base.join("current")).is_ok() {
            return current;
        }
    }
    exe.to_path_buf()
}

pub fn installer_startup() -> bool {
    if std::env::args_os().nth(1).as_deref() != Some(std::ffi::OsStr::new("--apc-install-bundle")) {
        return false;
    }
    let args: Vec<_> = std::env::args_os().skip(2).collect();
    let result = if args.len() == 2 {
        install(Path::new(&args[0]), Path::new(&args[1]), |exe| {
            Command::new(exe).arg("--version").status().is_ok_and(|s| s.success())
        })
    } else {
        Err(io::Error::other("expected source executable and destination entry point"))
    };
    if let Err(error) = result {
        crate::logs::error!("bundle install failed: {error}");
        std::process::exit(1);
    }
    std::process::exit(0)
}

pub fn source_is_bundle(path: &Path) -> bool {
    bundle(path).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_the_exact_bundle_executable_has_a_bundle_root() {
        assert_eq!(
            bundle(Path::new("/share/Apollo Core.app/Contents/MacOS/apc")),
            Some(Path::new("/share/Apollo Core.app"))
        );
        for path in
            ["/bin/apc", "/x.app/Contents/MacOS/apc", "/x/Contents/MacOS/apc", "/Apollo Core.app/Contents/MacOS/other"]
        {
            assert!(bundle(Path::new(path)).is_none(), "{path}");
        }
    }
    #[test]
    fn only_missing_processes_or_executables_are_safe_to_skip() {
        for code in [libc::ESRCH, libc::ENOENT] {
            assert!(executable_is_gone(&io::Error::from_raw_os_error(code)), "errno {code}");
        }
        for code in [libc::EPERM, libc::EACCES, libc::EIO] {
            assert!(!executable_is_gone(&io::Error::from_raw_os_error(code)), "errno {code}");
        }
        assert!(!executable_is_gone(&io::Error::other("unknown failure")));
    }

    #[test]
    fn live_paths_include_this_process() {
        let paths = live_executables().unwrap();
        assert!(paths.contains(&std::env::current_exe().unwrap().canonicalize().unwrap()));
    }

    #[test]
    fn another_vendor_is_not_a_core_release() {
        assert!(verify(Path::new("/bin/ls")).is_err());
    }

    #[test]
    fn bundle_base_is_shared_by_active_and_retained_paths() {
        for path in ["/share/core/active/Apollo Core.app", "/share/core/versions/123/Apollo Core.app"] {
            assert_eq!(base_directory(Path::new(path)), Path::new("/share/core"));
        }
    }

    #[test]
    fn atomic_activation_preserves_old_inodes_and_recovers_interrupted_slots() {
        use std::os::unix::fs::MetadataExt;
        let root = std::env::temp_dir().join(format!("apc-activation-{}", super::super::random_hex()));
        let active = root.join("active/Apollo Core.app");
        let versions = root.join("versions");
        let first = versions.join("first/Apollo Core.app");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(active.parent().unwrap()).unwrap();
        std::fs::write(first.join("image"), "A").unwrap();
        activate(&first, &active).unwrap();
        let inode = std::fs::metadata(active.join("image")).unwrap().ino();
        let second = versions.join("second/Apollo Core.app");
        std::fs::create_dir_all(&second).unwrap();
        std::fs::write(second.join("image"), "B").unwrap();
        activate(&second, &active).unwrap();
        assert_eq!(std::fs::read_to_string(active.join("image")).unwrap(), "B");
        assert_eq!(std::fs::metadata(second.join("image")).unwrap().ino(), inode);
        assert!(activate(&root.join("missing"), &active).is_err());
        assert_eq!(std::fs::read_to_string(active.join("image")).unwrap(), "B");
        // A crash after the exchange leaves the old app in its staging slot.
        // Unknown process inventory must preserve it, just like a live holder.
        reclaim(&versions, Err(io::Error::other("unreadable process"))).unwrap();
        assert!(second.exists());
        reclaim(&versions, Ok(vec![second.join(EXECUTABLE)])).unwrap();
        assert!(second.exists());
        reclaim(&versions, Ok(vec![])).unwrap();
        assert!(!second.exists());
        assert!(active.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reclaim_keeps_live_bundles_and_removes_unused_ones() {
        let root = std::env::temp_dir().join(format!("apc-previous-{}", super::super::random_hex()));
        let active = root.join("active/Apollo Core.app/Contents/MacOS");
        std::fs::create_dir_all(&active).unwrap();
        std::fs::create_dir_all(root.join("unused/Apollo Core.app")).unwrap();
        reclaim(&root, Ok(vec![active.join("apc")])).unwrap();
        assert!(active.exists());
        assert!(!root.join("unused").exists());
        std::fs::remove_dir_all(root).unwrap();
    }
}
