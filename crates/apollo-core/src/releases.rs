//! Released builds, on this repository's GitHub Releases: each has a list
//! (`manifest.json`) of its files and their checksums. A server named by
//! `APC_RELEASES_URL` has them as `core/latest.json` and
//! `core/<version>/manifest.json` (tests, mirrors). curl, sha256sum/shasum (Windows: its own crypto) and tar do
//! the work: no HTTP or crypto code in apc for something run this rarely.

use crate::rpc::RpcError;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const HOME: &str = "https://github.com/ForYouzi/apollo-core/releases";

#[derive(Deserialize)]
pub struct Manifest {
    pub version: String,
    pub generation: u32,
    pub targets: BTreeMap<String, Target>,
}

#[derive(Deserialize)]
pub struct Target {
    pub url: String,
    pub sha256: String,
}

fn list(version: Option<&str>) -> String {
    let named = std::env::var("APC_RELEASES_URL").ok();
    match (named.as_deref().map(|url| url.trim_end_matches('/')), version) {
        (Some(base), Some(v)) => format!("{base}/core/{v}/manifest.json"),
        (Some(base), None) => format!("{base}/core/latest.json"),
        (None, Some(v)) => format!("{HOME}/download/v{v}/manifest.json"),
        (None, None) => format!("{HOME}/latest/download/manifest.json"),
    }
}

fn unavailable(why: String) -> RpcError {
    RpcError::new("unavailable", why, format!("check your connection; the releases are at {HOME}"))
}

fn curl(url: &str, to: &Path) -> Result<(), RpcError> {
    // Quiet: our error says what failed, and piped stderr is one JSON error.
    let mut curl = Command::new("curl");
    crate::platform::no_window(&mut curl);
    let ok = curl
        .args(["-fsL", "--retry", "2", "--connect-timeout", "10"])
        // Neither a download that stopped nor one that crawls is waited for, for good.
        .args(["--speed-limit", "1000", "--speed-time", "30", "--max-time", "1800", "-o"])
        .arg(to)
        .arg(url)
        .stderr(Stdio::null())
        .status();
    match ok {
        Ok(s) if s.success() => Ok(()),
        _ => Err(unavailable(format!("cannot download {url}"))),
    }
}

/// The latest release's list, or one version's.
pub fn manifest(version: Option<&str>, scratch: &Path) -> Result<Manifest, RpcError> {
    let url = list(version);
    let file = scratch.join("manifest.json");
    curl(&url, &file)?;
    let bytes = std::fs::read(&file).map_err(|e| unavailable(e.to_string()))?;
    serde_json::from_slice(&bytes).map_err(|e| unavailable(format!("{url} is not a release list: {e}")))
}

/// Windows' own tar opens zips; Git Bash's GNU tar, often first on PATH there, can't.
fn tar_program() -> PathBuf {
    match std::env::var_os("SystemRoot") {
        Some(root) if cfg!(windows) => Path::new(&root).join(r"System32\tar.exe"),
        _ => "tar".into(),
    }
}

#[cfg(windows)]
fn sha256(file: &Path) -> Option<String> {
    crate::platform::sha256(&std::fs::read(file).ok()?)
}

#[cfg(unix)]
fn sha256(file: &Path) -> Option<String> {
    let run =
        |cmd: &str, args: &[&str]| Command::new(cmd).args(args).arg(file).output().ok().filter(|o| o.status.success());
    let out = run("sha256sum", &[]).or_else(|| run("shasum", &["-a", "256"]))?;
    String::from_utf8_lossy(&out.stdout).split_whitespace().next().map(String::from)
}

/// Whether it did its work, or what it said: for the caller, since core's own stderr is its log.
pub(crate) fn succeeded(program: &str, done: std::io::Result<std::process::Output>) -> Result<(), String> {
    match done {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => {
            let said = String::from_utf8_lossy(&out.stderr);
            Err(format!("{program} ended with {}: {}", out.status, said.trim()))
        }
        Err(e) => Err(format!("cannot run {program}: {e}")),
    }
}

/// Downloads `m`'s build for `target` (`linux-x86_64`) into `scratch`,
/// checks it against the list, unpacks it: the path of the program in it, which
/// before v0.0.2 is only called `apc`. Windows builds are a zip (the exe and
/// its ConPTY); Windows' own tar unpacks it.
pub fn download(m: &Manifest, target: &str, scratch: &Path, bundle: bool) -> Result<PathBuf, RpcError> {
    let tar = fetch(m, target, scratch)?;
    let mut unpack = Command::new(tar_program());
    crate::platform::no_window(&mut unpack);
    let done = unpack.arg("-xf").arg(&tar).arg("-C").arg(scratch).output();
    succeeded("tar", done).map_err(|why| {
        RpcError::new("refused", format!("cannot unpack v{}'s download for {target}: {why}", m.version), "")
    })?;
    // macOS archives hold the signed bundle, and a bare executable for installs that take no bundle.
    let suffix = if target.starts_with("windows") { ".exe" } else { "" };
    let in_dir = |dir: &str| {
        let files =
            [crate::names::NAME, crate::names::SHORT].map(|name| scratch.join(dir).join(format!("{name}{suffix}")));
        files.into_iter().find(|file| file.is_file())
    };
    let bundled = (bundle && target.starts_with("macos-")).then(|| in_dir("Apollo Core.app/Contents/MacOS")).flatten();
    let Some(bin) = bundled.or_else(|| in_dir("")) else {
        return Err(RpcError::new(
            "refused",
            format!("v{}'s download for {target} holds no apollo-core", m.version),
            "",
        ));
    };
    crate::platform::verify_release_bundle(&bin)
        .map_err(|e| RpcError::new("refused", format!("invalid release signature: {e}"), ""))?;
    Ok(bin)
}

/// Downloads `m`'s archive for `target` into `scratch` and checks it against
/// the list: its path, still packed.
pub fn fetch(m: &Manifest, target: &str, scratch: &Path) -> Result<PathBuf, RpcError> {
    let t = m.targets.get(target).ok_or_else(|| {
        RpcError::new("refused", format!("v{} has no build for {target}", m.version), "install apc there yourself")
    })?;
    let archive = if target.starts_with("windows") { "zip" } else { "tar.gz" };
    let file = scratch.join(format!("apollo-core-{target}.{archive}"));
    curl(&t.url, &file)?;
    if sha256(&file).as_deref() != Some(t.sha256.as_str()) {
        return Err(RpcError::new(
            "refused",
            format!("the download of v{} for {target} is damaged (checksum mismatch)", m.version),
            "try again",
        ));
    }
    Ok(file)
}

/// A private folder for one download, removed when dropped.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new() -> Result<Scratch, RpcError> {
        let dir =
            std::env::temp_dir().join(format!("apc-download-{}-{}", std::process::id(), crate::platform::random_hex()));
        crate::platform::private_dir(&dir).map_err(|e| RpcError::internal(e.to_string()))?;
        Ok(Scratch(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `0.1.9` is older than `0.2.0`; anything that is no version is not older.
pub(crate) fn older(a: &str, b: &str) -> bool {
    let parts = |v: &str| -> Option<Vec<u64>> { v.trim().split(['.', '-']).take(3).map(|p| p.parse().ok()).collect() };
    matches!((parts(a), parts(b)), (Some(a), Some(b)) if a < b)
}

/// This machine as release targets name it: `linux-x86_64`, `macos-aarch64`.
pub fn this_target() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}
