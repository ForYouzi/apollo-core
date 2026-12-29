//! `hc update`: swap this hc for another build, keep the terminals running.

use super::*;

/// What a binary says when asked, if it runs.
fn says(path: &std::path::Path, what: &str) -> Option<String> {
    let out = std::process::Command::new(path).arg(what).stdin(std::process::Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The herdr-core a binary matches (`hc 0.1.23`), if it is a working hc. As `apc` it says that after its own.
pub(super) fn version_of(path: &std::path::Path) -> Option<String> {
    let v = says(path, "--version")?;
    let matches =
        v.strip_prefix("apc ").and_then(|v| v.split_once("(herdr-core ")).map(|(_, v)| v.trim_end_matches(')'));
    matches.map(|v| format!("hc {v}")).or_else(|| v.starts_with("hc ").then_some(v))
}

/// A release name for `--version`: `0.1.4` (it goes into a URL).
pub(super) fn release_version(s: &str) -> Result<String, String> {
    let parts: Vec<&str> = s.split('.').collect();
    let number = |p: &&str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    if parts.len() == 3 && parts.iter().all(number) {
        Ok(s.into())
    } else {
        Err(format!("expected a release like 0.1.4, got {s:?}"))
    }
}

/// `0.1.9` is older than `0.2.0`; anything unparsed is not older.
pub(super) fn older(a: &str, b: &str) -> bool {
    let parts = |v: &str| -> Option<Vec<u64>> {
        v.trim_start_matches("hc ").split(['.', '-']).take(3).map(|p| p.parse().ok()).collect()
    };
    matches!((parts(a), parts(b)), (Some(a), Some(b)) if a < b)
}

/// The installed binary can be current while a core started before it was
/// replaced is still running. Do not start a core just to check its version.
pub(super) fn up_to_date(paths: &Paths, release: &str, human: String) -> Result<Out, RpcError> {
    let this = format!("hc {}", env!("CARGO_PKG_VERSION"));
    if let Ok(exe) = std::env::current_exe().and_then(|exe| exe.canonicalize()) {
        crate::platform::link_apc(&exe);
    }
    let mut out = Out { json: json!({"release": release, "now": this, "updated": false}), human };
    if let Some(stream) = client::connect_existing(paths) {
        let status = client::call(&stream, "server.status", json!({}))?;
        // One of Herdr's own has no release: this one, which matches it, takes over.
        let matched = status["version"].as_str().unwrap_or_default();
        let before = status["release"].as_str().is_none_or(|r| older(r, crate::releases::RELEASE));
        if older(matched, &this) || (matched == env!("CARGO_PKG_VERSION") && before) {
            client::call(&stream, "server.restart", json!({}))?;
            wait_closed(&stream);
            let status = call(paths, "server.status", json!({}))?;
            out.json["restarted"] = true.into();
            out.json["pid"] = status["pid"].clone();
            out.human.push_str(&format!("; older core restarted (pid {}), terminals kept", status["pid"]));
        }
    }
    Ok(out)
}

/// Finds a working installed `hc` when `--from` is the running binary itself:
/// first the binary running this session's core, then the default user install
/// directory (never grabbing unrelated binaries from PATH).
fn find_installed_other_than(paths: &Paths, exclude: &std::path::Path) -> Option<(std::path::PathBuf, String)> {
    let mut candidates = Vec::new();
    if let Some(stream) = client::connect_existing(paths)
        && let Ok(status) = client::call(&stream, "server.status", json!({}))
        && let Some(pid) = status["pid"].as_u64().and_then(|p| u32::try_from(p).ok())
        && let Some(exe) = crate::platform::process_exe(pid)
    {
        candidates.push(exe);
    }
    candidates.extend(crate::platform::default_install_candidates());
    for candidate in candidates {
        if let Ok(canon) = candidate.canonicalize()
            && canon.is_file()
            && canon != exclude
            && let Some(version) = version_of(&canon)
        {
            return Some((canon, version));
        }
    }
    None
}

/// Swaps the binary this hc runs from for `from`, then restarts the core
/// the planned way: every terminal keeps running. One swap path, for people
/// and for apps that bundle hc.
pub(super) fn update(paths: &Paths, from: &std::path::Path, force: bool) -> Result<Out, RpcError> {
    let source = crate::platform::update_source(from);
    let from = source.as_path();
    let refused = |why: String, hint: &str| RpcError::new("refused", why, hint);
    let exe = std::env::current_exe().and_then(|e| e.canonicalize()).map_err(|e| RpcError::internal(e.to_string()))?;
    let from_canon = from.canonicalize().ok();
    let (dest, dest_version) = if from_canon.as_deref() == Some(exe.as_path()) {
        let (path, version) = find_installed_other_than(paths, &exe).ok_or_else(|| {
            refused(
                format!("{} is the --from source itself; refusing to replace it in place", exe.display()),
                &format!("run your installed hc instead: hc update --from {}", from.display()),
            )
        })?;
        (path, Some(version))
    } else {
        (exe.clone(), None)
    };
    let shown = dest.display().to_string();
    if let Some(manager) = client::installed_by_path(&dest) {
        let how = match manager {
            "homebrew" => "brew upgrade herdr-core",
            "nix" => "update it in your Nix configuration",
            "mise" => "mise upgrade herdr-core",
            _ => {
                return Err(refused(
                    format!("{} isn't writable by you", dest.parent().unwrap().display()),
                    "update herdr-core the way it was installed (package manager, or sudo)",
                ));
            }
        };
        return Err(refused(format!("{shown} belongs to {manager}"), how));
    }
    let was = dest_version.unwrap_or_else(|| format!("hc {}", env!("CARGO_PKG_VERSION")));
    let now = version_of(from).ok_or_else(|| refused(format!("{} is not a working hc", from.display()), ""))?;
    // Two of ours compare by release, any other two by the herdr-core they match.
    let releases = says(from, "--release").zip(says(&dest, "--release"));
    let (new, old) = releases.unwrap_or_else(|| (now.clone(), was.clone()));
    if older(&new, &old) && !force {
        return Err(refused(format!("{new} is older than this {old}"), "--force to go back anyway"));
    }
    // Staged beside it, checked, then swapped in: never a half-written hc.
    crate::platform::swap_in(from, &dest, |staged| version_of(staged).as_deref() == Some(now.as_str())).map_err(
        |e| match (e.kind(), crate::platform::bundle_update_hint()) {
            (std::io::ErrorKind::InvalidData, _) => refused(format!("the copy of {} does not run", from.display()), ""),
            (std::io::ErrorKind::InvalidInput, Some(hint)) => refused(e.to_string(), hint),
            _ => RpcError::internal(format!("cannot replace {shown}: {e}")),
        },
    )?;
    crate::platform::link_apc(&dest);
    let restarted = match client::connect_existing(paths) {
        Some(stream) => {
            client::call(&stream, "server.restart", json!({}))?;
            wait_closed(&stream);
            true
        }
        None => false,
    };
    let status = if dest != exe {
        let out = std::process::Command::new(&dest)
            .args(["--json", "server", "restart"])
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| RpcError::internal(e.to_string()))?;
        if !out.status.success() {
            return Err(RpcError::internal(String::from_utf8_lossy(&out.stderr).trim().to_string()));
        }
        serde_json::from_slice(&out.stdout).map_err(|e| RpcError::internal(e.to_string()))?
    } else {
        call(paths, "server.status", json!({}))?
    };
    let human = format!(
        "{shown}: {was} -> {now}; core running again (pid {}), terminals kept{}",
        status["pid"],
        crate::platform::privacy_upgrade_notice(&dest)
    );
    let json = json!({"path": shown, "was": was, "now": now, "restarted": restarted, "pid": status["pid"]});
    Ok(Out { json, human })
}
