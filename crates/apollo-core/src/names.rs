//! What the program is called: `apollo-core`, and beside it `apc`, a link to it.

use crate::platform;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub(crate) const NAME: &str = "apollo-core";
pub(crate) const SHORT: &str = "apc";
/// The first version of that name. One before it is only called `apc`.
pub(crate) const SINCE: &str = "0.0.2";

fn is(path: &Path, name: &str) -> bool {
    path.file_name().is_some_and(|file| file.eq_ignore_ascii_case(file_name(name)))
}

pub(crate) fn file_name(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

/// Whether this can be the file of a core or holder that runs: an update may have moved it aside.
pub(crate) fn is_ours(exe: &Path) -> bool {
    exe.file_name().is_some_and(|file| [NAME, SHORT].iter().any(|name| file.to_string_lossy().contains(name)))
}

/// The path to remember for one started as `exe`: the program's own name where `exe` is the link to it.
pub(crate) fn own(exe: PathBuf) -> PathBuf {
    let name = exe.with_file_name(file_name(NAME));
    if is(&exe, SHORT) && platform::same_program(&exe, &name) { name } else { exe }
}

/// `exe`, or our `apc` beside it once a version from before the name took its place.
pub(crate) fn present(exe: PathBuf) -> PathBuf {
    let short = exe.with_file_name(file_name(SHORT));
    if is(&exe, NAME) && !exe.exists() && version_of(&short).is_some() { short } else { exe }
}

/// What a program says it is (`apollo-core 0.2.0`), if it is a working one of ours.
pub(crate) fn version_of(path: &Path) -> Option<String> {
    let out = Command::new(path).arg("--version").stdin(Stdio::null()).output().ok()?;
    let says = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && says.starts_with("apollo-core ")).then_some(says)
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Place {
    Free,
    Ours,
    /// Another program, which is never replaced.
    Taken,
}

/// What is in the place of a name. A link between our two names that leads nowhere is nothing.
pub(crate) fn look(path: &Path) -> Place {
    if path.exists() {
        return if version_of(path).is_some() { Place::Ours } else { Place::Taken };
    }
    match std::fs::read_link(path) {
        Ok(to) if [NAME, SHORT].iter().any(|name| to == Path::new(name)) => Place::Free,
        Err(_) if path.symlink_metadata().is_err() => Place::Free,
        _ => Place::Taken,
    }
}

/// Where a build goes, and what becomes of its other name.
#[derive(PartialEq, Debug)]
pub(crate) struct Plan {
    pub file: PathBuf,
    pub link: Option<PathBuf>,
    pub remove: Option<PathBuf>,
}

/// For a build that replaces the one at `dest`. `short_only`: it is from before the name.
pub(crate) fn plan(dest: &Path, short_only: bool, look: impl Fn(&Path) -> Place) -> io::Result<Plan> {
    let (name, short) = (dest.with_file_name(file_name(NAME)), dest.with_file_name(file_name(SHORT)));
    let taken = |path: &Path| {
        let why = format!("{} is another program", path.display());
        Err(io::Error::new(io::ErrorKind::AlreadyExists, why))
    };
    if !is(dest, NAME) && !is(dest, SHORT) {
        return Ok(Plan { file: dest.into(), link: None, remove: None });
    }
    if short_only {
        return match look(&short) {
            Place::Taken => taken(&short),
            _ => Ok(Plan { file: short, link: None, remove: (look(&name) == Place::Ours).then_some(name) }),
        };
    }
    match look(&name) {
        Place::Taken if is(dest, NAME) => taken(&name),
        Place::Taken => Ok(Plan { file: short, link: None, remove: None }),
        _ => Ok(Plan { link: (look(&short) != Place::Taken).then_some(short), file: name, remove: None }),
    }
}

/// v0.0.1's own update leaves only `apc`: the program's name goes beside it, as a link. The next
/// update turns them round.
pub(crate) fn complete(exe: &Path) {
    for short in exe.canonicalize().into_iter().chain(platform::links_to(exe)) {
        let name = short.with_file_name(file_name(NAME));
        if !is(&short, SHORT) || name.symlink_metadata().is_ok() || crate::client::installed_by_path(&short).is_some() {
            continue;
        }
        // In a macOS bundle both have a file of their own to lead to.
        let inside = std::fs::read_link(&short).map(|to| to.with_file_name(NAME)).ok().filter(|to| to.exists());
        if let Err(e) = platform::link_program(&inside.unwrap_or(short), &name) {
            crate::logs::error!("cannot put {} there: {e}", name.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_build_goes_to_its_name_and_never_over_another_program() {
        use Place::*;
        let at = |name: &str| Path::new("dir").join(file_name(name));
        let plan = |dest: &str, short_only, name, short| {
            let look = |path: &Path| if is(path, NAME) { name } else { short };
            plan(&at(dest), short_only, look).ok().map(|p| (p.file, p.link, p.remove))
        };
        let (name, short) = (at(NAME), at(SHORT));
        for there in [Free, Ours] {
            for dest in [NAME, SHORT] {
                assert_eq!(plan(dest, false, there, Ours), Some((name.clone(), Some(short.clone()), None)));
            }
        }
        assert_eq!(plan(NAME, false, Ours, Free), Some((name.clone(), Some(short.clone()), None)));
        assert_eq!(plan(NAME, false, Ours, Taken), Some((name.clone(), None, None)));
        assert_eq!(plan(NAME, false, Taken, Free), None);
        assert_eq!(plan(SHORT, false, Taken, Ours), Some((short.clone(), None, None)));
        // Back to a version from before the name.
        assert_eq!(plan(NAME, true, Ours, Free), Some((short.clone(), None, Some(name))));
        assert_eq!(plan(SHORT, true, Taken, Ours), Some((short, None, None)));
        assert_eq!(plan(NAME, true, Ours, Taken), None);
        assert_eq!(plan("other", false, Taken, Taken), Some((at("other"), None, None)));
    }
}
