//! Releases: the install script, `apc update` from the release list, and apc
//! on a machine of another OS or CPU, all against a fake releases site
//! (python3's http.server) built from this very binary.

#![cfg(unix)] // Windows: tests/windows.rs

mod common;

use common::*;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

const ROOT: &str = env!("CARGO_MANIFEST_DIR");
/// This build's version: what scripts/manifest writes, what apc says it is.
const THIS: &str = env!("CARGO_PKG_VERSION");
/// A release newer than this build (it is this build inside, dressed up).
const NEWER: &str = "9.9.9";

#[cfg(target_os = "macos")]
fn live_executable(pid: i64) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    let mut buf = [0u8; 4096];
    let len = unsafe { libc::proc_pidpath(pid as i32, buf.as_mut_ptr().cast(), buf.len() as u32) };
    assert!(len > 0);
    let len = buf.iter().position(|b| *b == 0).unwrap();
    PathBuf::from(std::ffi::OsStr::from_bytes(&buf[..len]))
}

/// A releases site with this build as `version`, for `targets`.
struct Releases {
    root: PathBuf,
    url: String,
    server: Child,
}

impl Releases {
    fn new(s: &Session, version: &str, targets: &[&str]) -> Releases {
        let root = s.root.join("releases");
        std::fs::create_dir_all(&root).unwrap();
        let ready = root.join("server-port");
        let server = Command::new("python3")
            .arg(format!("{ROOT}/tests/releases_server.py"))
            .arg(&ready)
            .current_dir(&root)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::inherit())
            .spawn()
            .unwrap();
        let mut r = Releases { root, url: String::new(), server };
        let mut port = None;
        wait_until("the releases site", || {
            assert!(r.server.try_wait().unwrap().is_none(), "the releases site exited before becoming ready");
            port = std::fs::read_to_string(&ready).ok().and_then(|text| text.parse::<u16>().ok());
            port.is_some()
        });
        r.url = format!("http://127.0.0.1:{}", port.unwrap());
        let dir = r.root.join("core").join(version);
        std::fs::create_dir_all(&dir).unwrap();
        for t in targets {
            let tar = dir.join(format!("apollo-core-{t}.tar.gz"));
            if cfg!(target_os = "macos") && t.starts_with("macos-") {
                let app = s.root.join("Apollo Core.app");
                let standalone = s.root.join("apollo-core");
                std::fs::copy(BIN, &standalone).unwrap();
                for (script, args) in [
                    ("mac-bundle", vec![PathBuf::from(BIN), app.clone()]),
                    ("mac-sign", vec![app.clone()]),
                    ("mac-sign", vec![standalone]),
                    ("package", vec![app, tar]),
                ] {
                    let out = Command::new("bash")
                        .arg(format!("{ROOT}/../../scripts/{script}"))
                        .args(args)
                        .env_remove("APPLE_CERTIFICATE_P12")
                        .env_remove("APPLE_CERTIFICATE_PASSWORD")
                        .output()
                        .unwrap();
                    assert!(out.status.success(), "{script}: {out:?}");
                }
                continue;
            }
            let pack = format!("{ROOT}/../../scripts/package");
            assert!(Command::new("sh").arg(pack).arg(BIN).arg(tar).status().unwrap().success());
        }
        let out = Command::new(format!("{ROOT}/../../scripts/manifest"))
            .arg(&dir)
            .env("RELEASES_URL", &r.url)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        // Dressed up as `version`: its field and its links.
        let manifest = String::from_utf8(out.stdout)
            .unwrap()
            .replace(&format!("\"version\": \"{THIS}\""), &format!("\"version\": \"{version}\""))
            .replace(&format!("/core/{THIS}/"), &format!("/core/{version}/"));
        std::fs::write(dir.join("manifest.json"), &manifest).unwrap();
        std::fs::write(r.root.join("core/latest.json"), &manifest).unwrap();
        r
    }
}

impl Drop for Releases {
    fn drop(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
    }
}

fn here() -> String {
    let arch = if std::env::consts::ARCH == "aarch64" { "aarch64" } else { "x86_64" };
    format!("{}-{arch}", std::env::consts::OS)
}

/// Both are there, are one program, and `apollo-core` is it: a file, or a link into the macOS bundle.
fn both_names(bin: &Path) {
    let [name, short] = ["apollo-core", "apc"].map(|name| bin.join(name));
    assert_eq!(name.canonicalize().unwrap(), short.canonicalize().unwrap());
    assert_eq!(name.canonicalize().unwrap().file_name().unwrap(), "apollo-core");
    assert!(short.is_symlink());
    let names: Vec<_> = std::fs::read_dir(bin).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names.len(), 2, "nothing left: {names:?}");
}

#[test]
fn the_install_script_installs_and_then_updates_without_stopping_anything() {
    let mut s = Session::new();
    let r = Releases::new(&s, THIS, &[&here()]);
    let bin = s.root.join("bin");
    let install = |s: &Session| {
        let mut cmd = s.program("sh");
        cmd.arg(format!("{ROOT}/../../distribution/install.sh")).env("PATH", "/usr/bin:/bin");
        let out = cmd.env("APC_RELEASES_URL", &r.url).env("APC_INSTALL_DIR", &bin).output().unwrap();
        assert!(
            out.status.success(),
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    assert!(install(&s).contains("installed"));
    both_names(&bin);
    if cfg!(target_os = "macos") {
        let bundle = s.root.join(".local/share/apollo-core/active/Apollo Core.app");
        assert!(bundle.join("Contents/Info.plist").is_file());
        let program = bundle.join("Contents/MacOS/apollo-core").canonicalize().unwrap();
        assert_eq!(bin.join("apc").canonicalize().unwrap(), program);
    }
    // Again, with a link gone: it comes back.
    for name in ["apc", "apollo-core"] {
        if name == "apc" || cfg!(target_os = "macos") {
            std::fs::remove_file(bin.join(name)).unwrap();
            assert!(install(&s).contains("updated"));
            both_names(&bin);
        }
    }

    s.bin = bin.join("apc");
    if cfg!(target_os = "macos") {
        let (_, err) = s.err(&["update", "--from", BIN]);
        assert_eq!(err["error"]["kind"], "refused");
        assert!(err["error"]["hint"].as_str().unwrap().contains("Apollo Core.app"));
        let source = s.root.join("Apollo Core.app");
        assert_eq!(s.json(&["update", "--from", source.to_str().unwrap()])["now"], format!("apollo-core {THIS}"));
    }
    let t = run(&s, &["sh", "-c", "while read l; do echo got-$l; done"]);
    use std::os::unix::fs::MetadataExt;
    let holder_inode = std::fs::metadata(&s.bin).unwrap().ino();
    let holder_path = s.bin.canonicalize().unwrap();
    let status = s.json(&["server", "status"]);
    let pid = status["pid"].clone();
    assert!(install(&s).contains("updated"), "again: an update");
    assert_ne!(s.json(&["server", "status"])["pid"], pid, "the planned restart");
    s.json(&["send", &t, "still"]);
    wait_until("the terminal kept running", || text(&s, &t).contains("got-still"));
    if cfg!(target_os = "macos") {
        assert_eq!(s.bin.canonicalize().unwrap(), holder_path, "the newest bundle has one fixed physical path");
        assert_ne!(std::fs::metadata(&holder_path).unwrap().ino(), holder_inode, "the fixed path has the new image");
        let previous = s.root.join(".local/share/apollo-core/versions");
        let retained: Vec<_> = std::fs::read_dir(&previous)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|slot| {
                std::fs::metadata(slot.join("Apollo Core.app/Contents/MacOS/apollo-core"))
                    .is_ok_and(|m| m.ino() == holder_inode)
            })
            .collect();
        assert_eq!(retained.len(), 1, "the original holder's bundle is still on disk");
        #[cfg(target_os = "macos")]
        {
            let resolved = live_executable(status["holder"]["pid"].as_i64().unwrap());
            assert!(resolved.starts_with(retained[0].canonicalize().unwrap()));
            assert_eq!(std::fs::metadata(&resolved).unwrap().ino(), holder_inode);
        }
        let second = run(&s, &["sh", "-c", "while read l; do echo second-$l; done"]);
        let second_inode = std::fs::metadata(&s.bin).unwrap().ino();
        assert!(install(&s).contains("updated"));
        assert_eq!(s.bin.canonicalize().unwrap(), holder_path);
        assert_ne!(std::fs::metadata(&s.bin).unwrap().ino(), second_inode);
        // Further installs must retain both old holders, not just the last version.
        assert!(retained.iter().all(|slot| slot.exists()));
        for (id, expected) in [(&t, "got-third"), (&second, "second-third")] {
            s.json(&["send", id, "third"]);
            wait_until("old shells survive repeated updates", || text(&s, id).contains(expected));
        }
        let archived = retained[0].join("Apollo Core.app/Contents/MacOS/apc");
        let out = s.program(archived.to_str().unwrap()).args(["server", "restart"]).output().unwrap();
        assert!(out.status.success(), "a retained executable can restart the newest core: {out:?}");
        #[cfg(target_os = "macos")]
        assert_eq!(live_executable(s.json(&["server", "status"])["pid"].as_i64().unwrap()), holder_path);
        let newest = run(&s, &["sh", "-c", "echo newest"]);
        wait_until("new terminals use the newest core", || text(&s, &newest).contains("newest"));
    }
    drop(r);
}

#[test]
fn a_macos_system_install_uses_the_standalone_release() {
    use std::os::unix::fs::PermissionsExt;
    let s = Session::new();
    let tools = s.root.join("sudo-tools");
    std::fs::create_dir(&tools).unwrap();
    let r = Releases::new(&s, THIS, &["macos-x86_64"]);
    for (name, script) in [("uname", "if [ \"$1\" = -s ]; then echo Darwin; else echo x86_64; fi"), ("id", "echo 0")] {
        let path = tools.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let out = s
        .program("sh")
        .arg(format!("{ROOT}/../../distribution/install.sh"))
        .env("PATH", format!("{}:/usr/bin:/bin", tools.display()))
        .env("APC_RELEASES_URL", &r.url)
        .env("APC_INSTALL_DIR", s.root.join("system-bin"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    both_names(&s.root.join("system-bin"));
    assert!(!s.root.join("system-bin/apollo-core").is_symlink());
    assert!(!s.root.join(".local/share/apollo-core/current").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn the_install_script_installs_when_the_temp_dir_cannot_execute() {
    // The bug, reproduced as it happens on a host with a noexec /tmp: the
    // installer downloads and extracts fine, but the first `--version`
    // check is refused by the mount (EACCES). It must stage the binary on
    // the destination filesystem and install, not cry "wrong machine".
    let s = Session::new();
    let r = Releases::new(&s, THIS, &[&here()]);
    let bin = s.root.join("bin");
    let tmp = s.root.join("noexec-tmp");
    std::fs::create_dir(&tmp).unwrap();
    // The runner may forbid user namespaces (hardened CI): probe with a
    // no-op before relying on it, and skip when unprivileged mounting is out.
    let probe = Command::new("unshare").args(["-rm", "--map-root-user", "true"]).output().unwrap();
    if !probe.status.success() {
        return;
    }
    // Root inside a fresh mount namespace: a noexec tmpfs for TMPDIR, the
    // install dir on a normal filesystem. (Root cannot bypass noexec: the
    // refusal is a mount flag, not a permission bit.)
    let script = format!(
        "set -e; mount --make-rprivate /; mount -t tmpfs -o size=256M,noexec tmpfs {}; \
         export TAR_OPTIONS=--no-same-owner; \
         export APC_INSTALL_DIR={} TMPDIR={} APC_RELEASES_URL={}; \
         /usr/bin/sh {}/../../distribution/install.sh; \
         /usr/bin/sh {}/../../distribution/install.sh",
        tmp.display(),
        bin.display(),
        tmp.display(),
        r.url,
        ROOT,
        ROOT
    );
    let out = s
        .program("unshare")
        .env("PATH", "/usr/bin:/bin")
        .args(["-rm", "--map-root-user", "sh", "-c", &script])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains("does not run"), "the noexec mount was read as a wrong machine: {stdout}{stderr}");
    assert!(out.status.success(), "{stdout}{stderr}");
    assert!(stdout.contains("installed"));
    assert!(stdout.contains("updated"));
    both_names(&bin); // and the stage is cleaned up
}

#[cfg(target_os = "macos")]
#[test]
fn machine_installs_keep_the_complete_bundle() {
    for cross_arch in [false, true] {
        use std::os::unix::fs::PermissionsExt;
        let mut remote = Session::new();
        remote.bin = remote.root.join(".local/bin/apc");
        let mut local = Session::new();
        let target = if cross_arch { "macos-x86_64" } else { &here() };
        let r = Releases::new(&local, THIS, &[target]);
        let source = local.root.join("Apollo Core.app/Contents/MacOS/apc");
        let installed = local.root.join(".local/bin/apc");
        std::fs::create_dir_all(installed.parent().unwrap()).unwrap();
        let out = local
            .program(&source)
            .arg("--apc-install-bundle")
            .arg(&source)
            .arg(&installed)
            .env("PATH", "/usr/bin:/bin")
            .output()
            .unwrap();
        assert!(out.status.success(), "local bundle install: {out:?}");
        local.bin = installed.with_file_name("apc");
        assert!(local.bin.is_symlink());
        local.env.push(("APC_RELEASES_URL".into(), r.url.clone()));
        local.env.push(fake_ssh(&local, &[("bare", &remote)]));
        if cross_arch {
            // Force the released-build branch regardless of the test host CPU.
            let fake = remote.root.join("fakebin");
            std::fs::create_dir(&fake).unwrap();
            std::fs::write(fake.join("uname"), "#!/bin/sh\necho Darwin x86_64\n").unwrap();
            std::fs::set_permissions(fake.join("uname"), std::fs::Permissions::from_mode(0o755)).unwrap();
            // On Intel hosts use the other target instead.
            if std::env::consts::ARCH == "x86_64" {
                continue;
            }
        }
        let added = local.json(&["machine", "add", "bare", "--install"]);
        assert_eq!(added["name"], "bare");
        let current = remote.root.join(".local/share/apollo-core/current");
        assert!(current.join("Contents/Info.plist").is_file());
        local.json(&["machine", "update", "bare"]);
        if !cross_arch {
            let bundled = remote.bin.canonicalize().unwrap();
            let before = std::fs::read(&bundled).unwrap();
            local.bin = local.root.join("apollo-core");
            local.json(&["server", "restart"]); // core sends the build it runs
            let (_, error) = local.err(&["--json", "machine", "update", "bare"]);
            assert_eq!(error["error"]["kind"], "install_failed");
            assert!(error["error"]["message"].as_str().unwrap().contains("complete bundle"), "{error}");
            assert_eq!(remote.bin.canonicalize().unwrap(), bundled);
            assert_eq!(std::fs::read(&bundled).unwrap(), before);
        }
        local.json(&["machine", "rm", "bare"]);
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_root_remote_gets_the_independently_signed_standalone_release() {
    use std::os::unix::fs::PermissionsExt;
    let mut remote = Session::new();
    remote.bin = remote.root.join(".local/bin/apollo-core");
    let tools = remote.root.join("fakebin");
    std::fs::create_dir(&tools).unwrap();
    std::fs::write(tools.join("id"), "#!/bin/sh\necho 0\n").unwrap();
    std::fs::set_permissions(tools.join("id"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut local = Session::new();
    let r = Releases::new(&local, THIS, &[&here()]);
    let source = local.root.join("Apollo Core.app/Contents/MacOS/apc");
    local.bin = local.root.join(".local/bin/apc");
    std::fs::create_dir_all(local.bin.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&source, &local.bin).unwrap();
    local.env.push(("APC_RELEASES_URL".into(), r.url.clone()));
    local.env.push(fake_ssh(&local, &[("root", &remote)]));
    local.json(&["machine", "add", "root", "--install"]);
    for update in [false, true] {
        if update {
            local.json(&["machine", "update", "root"]);
        }
        assert!(!remote.bin.is_symlink());
        assert!(!remote.root.join(".local/share/apollo-core/current").exists());
        let out = Command::new("/usr/bin/codesign").args(["--verify", "--strict"]).arg(&remote.bin).output().unwrap();
        assert!(out.status.success(), "standalone signature: {out:?}");
    }
    local.json(&["machine", "rm", "root"]);
}

#[cfg(target_os = "macos")]
#[test]
fn concurrent_bundle_installers_and_a_self_update_share_one_active_path() {
    let s = Session::new();
    let _r = Releases::new(&s, THIS, &[&here()]);
    let bin = s.root.join("bin/apc");
    std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
    let source = s.root.join("Apollo Core.app/Contents/MacOS/apc");
    let spawn =
        || s.program(source.to_str().unwrap()).arg("--apc-install-bundle").arg(&source).arg(&bin).spawn().unwrap();
    let mut first = spawn();
    let mut second = spawn();
    assert!(first.wait().unwrap().success());
    assert!(second.wait().unwrap().success());
    let active =
        s.root.join(".local/share/apollo-core/active/Apollo Core.app/Contents/MacOS/apc").canonicalize().unwrap();
    assert_eq!(bin.canonicalize().unwrap(), active);
    // The source may be the same active bundle being replaced. Its copied
    // candidate must be complete before exchanging the live directories.
    assert!(
        s.program(bin.to_str().unwrap())
            .arg("--apc-install-bundle")
            .arg(&active)
            .arg(&active)
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(bin.canonicalize().unwrap(), active);
    assert!(s.program(bin.to_str().unwrap()).arg("--version").status().unwrap().success());
}

#[cfg(target_os = "macos")]
#[test]
fn a_bundle_update_preserves_read_only_aliases_to_the_active_executable() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let s = Session::new();
    let _r = Releases::new(&s, THIS, &[&here()]);
    let bin = s.root.join("bin/apc");
    std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
    let source = s.root.join("Apollo Core.app/Contents/MacOS/apc");
    let path_bin = s.root.join("path-bin");
    std::fs::create_dir(&path_bin).unwrap();
    let install = |dest: &Path| {
        s.program(source.to_str().unwrap())
            .arg("--apc-install-bundle")
            .arg(&source)
            .arg(dest)
            .env("APC_INSTALL_DIR", bin.parent().unwrap())
            .env("PATH", format!("{}:/usr/bin:/bin", path_bin.display()))
            .output()
            .unwrap()
    };
    assert!(install(&bin).status.success());
    let active = bin.canonicalize().unwrap();
    std::fs::set_permissions(bin.parent().unwrap(), std::fs::Permissions::from_mode(0o555)).unwrap();
    let out = install(&active);
    std::fs::set_permissions(bin.parent().unwrap(), std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(out.status.success(), "already-correct links need no writes: {out:?}");
    let alias = bin.with_file_name("apc");
    std::fs::remove_file(&alias).unwrap();
    symlink(&active, &alias).unwrap();
    let path_alias = path_bin.join("apc");
    symlink(&alias, &path_alias).unwrap();
    std::fs::set_permissions(bin.parent().unwrap(), std::fs::Permissions::from_mode(0o555)).unwrap();
    std::fs::set_permissions(&path_bin, std::fs::Permissions::from_mode(0o555)).unwrap();
    let out = install(&active);
    std::fs::set_permissions(bin.parent().unwrap(), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&path_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(out.status.success(), "correct direct and chained PATH aliases need no writes: {out:?}");
    assert_eq!(std::fs::read_link(&alias).unwrap(), active);
    assert_eq!(std::fs::read_link(&path_alias).unwrap(), alias);
    assert_eq!(path_alias.canonicalize().unwrap(), active);
}

#[cfg(target_os = "macos")]
#[test]
fn a_bundle_installer_never_replaces_a_host_application() {
    let s = Session::new();
    let _r = Releases::new(&s, THIS, &[&here()]);
    let host = s.root.join("Host.app/Contents/MacOS/apc");
    std::fs::create_dir_all(host.parent().unwrap()).unwrap();
    std::fs::copy(BIN, &host).unwrap();
    let source = s.root.join("Apollo Core.app/Contents/MacOS/apc");
    let before = std::fs::read(&host).unwrap();
    let out = s.program(source.to_str().unwrap()).arg("--apc-install-bundle").arg(&source).arg(&host).output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("host application"));
    assert_eq!(std::fs::read(host).unwrap(), before);
}

#[test]
fn an_install_never_replaces_another_program_of_either_name_or_other_files() {
    use std::os::unix::fs::PermissionsExt;
    // Even one that says `apc 0.0.0`, as another tool of that name would.
    for (name, body) in
        [("apollo-core", "#!/bin/sh\nexit 0\n"), ("apc", "#!/bin/sh\nexit 0\n"), ("apc", "#!/bin/sh\necho apc 0.0.0\n")]
    {
        let mut s = Session::new();
        let r = Releases::new(&s, THIS, &[&here()]);
        let bin = s.root.join("bin");
        std::fs::create_dir_all(bin.join("apc.staged/keep")).unwrap();
        std::fs::write(bin.join(name), body).unwrap();
        std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
        for again in [false, true] {
            let mut cmd = s.program("sh");
            cmd.arg(format!("{ROOT}/../../distribution/install.sh")).env("PATH", "/usr/bin:/bin");
            let out = output(cmd.env("APC_RELEASES_URL", &r.url).env("APC_INSTALL_DIR", &bin)).unwrap();
            assert_eq!(std::fs::read_to_string(bin.join(name)).unwrap(), body);
            let (said, failed) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            if name == "apollo-core" {
                assert!(!out.status.success() && failed.contains("another program"), "{out:?}");
                assert_eq!(std::fs::read_dir(&bin).unwrap().count(), 2, "nothing added or removed");
                break;
            }
            // Then core is there by its own name, and one line says so.
            assert!(out.status.success(), "{out:?}");
            assert_eq!(said.lines().filter(|l| l.contains("another program")).count(), 1, "{said}");
            assert!(said.contains(if again { "updated" } else { "installed" }), "{said}");
            assert_eq!(std::fs::read_dir(&bin).unwrap().count(), 3, "only apollo-core was added");
            s.bin = bin.join("apollo-core");
            assert_eq!(String::from_utf8_lossy(&s.apc(&["--version"]).stdout), format!("apollo-core {THIS}\n"));
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_bare_development_core_never_downloads_or_migrates_on_startup() {
    let mut s = Session::new();
    let bin = s.root.join(".local/bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::copy(BIN, bin.join("apc")).unwrap();
    s.bin = bin.join("apc");
    s.env.push(("APC_RELEASES_URL".into(), format!("file://{}/missing", s.root.display())));
    let pid = s.json(&["server", "status"])["pid"].clone();
    let t = run(&s, &["sh", "-c", "echo no-download"]);
    wait_until("a working bare core", || text(&s, &t).contains("no-download"));
    assert_eq!(s.json(&["server", "status"])["pid"], pid);
    assert!(!s.bin.is_symlink());
    assert!(!s.root.join(".local/share/apollo-core/Apollo Core.app").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn an_explicit_bundle_upgrade_restarts_before_its_first_new_holder() {
    let mut s = Session::new();
    let r = Releases::new(&s, THIS, &[&here()]);
    let bin = s.root.join(".local/bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::copy(BIN, bin.join("apc")).unwrap();
    s.bin = bin.join("apc");
    s.env.push(("APC_RELEASES_URL".into(), r.url.clone()));
    let pid = s.json(&["server", "status"])["pid"].clone();
    s.json(&["update", "--from", s.root.join("Apollo Core.app").to_str().unwrap()]);
    assert!(s.bin.is_symlink());
    assert_ne!(s.json(&["server", "status"])["pid"], pid);
    // No holder existed before migration: its first spawn must match the new
    // core, not the now-replaced bare executable's inode-based build identity.
    let t = run(&s, &["sh", "-c", "while read l; do echo got-$l; done"]);
    assert!(s.root.join(".local/share/apollo-core/active/Apollo Core.app/Contents/Info.plist").is_file());
    s.json(&["server", "restart"]);
    s.json(&["send", &t, "migrated"]);
    wait_until("terminal survives migration and later restart", || text(&s, &t).contains("got-migrated"));
}

/// Without a server named for it, everything comes from this project's releases on GitHub.
#[test]
fn installs_and_updates_come_from_our_own_releases() {
    let s = Session::new();
    let stub = s.root.join("stub");
    std::fs::create_dir_all(&stub).unwrap();
    let log = s.root.join("urls");
    std::fs::write(
        stub.join("curl"),
        format!("#!/bin/sh\nfor a; do case $a in https:*) echo \"$a\" >> {} ;; esac; done\nexit 22\n", log.display()),
    )
    .unwrap();
    Command::new("chmod").arg("755").arg(stub.join("curl")).status().unwrap();
    let path = format!("{}:/usr/bin:/bin", stub.display());
    let home = "https://github.com/ForYouzi/apollo-core/releases";
    let asked = |mut cmd: Command| {
        let _ = std::fs::remove_file(&log);
        let out = cmd.env("PATH", &path).env_remove("APC_RELEASES_URL").output().unwrap();
        assert!(!out.status.success());
        std::fs::read_to_string(&log).unwrap().trim().to_owned()
    };
    let install = |version: Option<&str>| {
        let mut cmd = s.program("sh");
        cmd.arg(format!("{ROOT}/../../distribution/install.sh")).env("APC_INSTALL_DIR", s.root.join("bin"));
        cmd.env_remove("APC_VERSION").envs(version.map(|v| ("APC_VERSION", v)));
        cmd
    };
    assert_eq!(asked(install(None)), format!("{home}/latest/download/manifest.json"));
    assert_eq!(asked(install(Some("0.0.2"))), format!("{home}/download/v0.0.2/manifest.json"));
    let update = |args: &[&str]| {
        let mut cmd = s.cmd();
        cmd.arg("update").args(args);
        cmd
    };
    assert_eq!(asked(update(&[])), format!("{home}/latest/download/manifest.json"));
    assert_eq!(asked(update(&["--version", "9.9.9"])), format!("{home}/download/v9.9.9/manifest.json"));
}

#[test]
fn apc_update_downloads_checks_and_swaps() {
    let mut s = Session::new();
    let r = Releases::new(&s, NEWER, &[&here()]);
    let dir = s.root.join(".local/bin");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(BIN, dir.join("apc")).unwrap();
    s.bin = dir.join("apc");
    s.env.push(("PATH".into(), "/usr/bin:/bin".into()));
    s.env.push(("APC_RELEASES_URL".into(), r.url.clone()));
    let pid = s.json(&["server", "status"])["pid"].clone();

    let up = s.json(&["update"]);
    assert_eq!((up["restarted"].as_bool(), up["release"].as_str()), (Some(true), Some(NEWER)), "{up}");
    assert_ne!(s.json(&["server", "status"])["pid"], pid);

    let tar = r.root.join(format!("core/{NEWER}/apollo-core-{}.tar.gz", here()));
    std::fs::write(&tar, b"not what the list says").unwrap();
    let (_, e) = s.err(&["--json", "update"]);
    assert_eq!(e["error"]["kind"], "refused", "a damaged download changes nothing: {e}");
    drop(r);
}

#[test]
fn apc_update_to_a_version_takes_at_least_that_one() {
    let mut s = Session::new();
    let r = Releases::new(&s, NEWER, &[&here()]);
    let dir = s.root.join(".local/bin");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(BIN, dir.join("apc")).unwrap();
    s.bin = dir.join("apc");
    s.env.push(("PATH".into(), "/usr/bin:/bin".into()));
    s.env.push(("APC_RELEASES_URL".into(), r.url.clone()));
    s.json(&["server", "status"]);

    let up = s.json(&["update", "--version", NEWER]);
    assert_eq!((up["restarted"].as_bool(), up["release"].as_str()), (Some(true), Some(NEWER)), "{up}");
    // Already that or newer: nothing changes, nothing is downloaded.
    let same = s.json(&["update", "--version", "0.0.1"]);
    assert_eq!((same["updated"].as_bool(), same["release"].as_str()), (Some(false), Some("0.0.1")), "{same}");
    let (_, e) = s.err(&["--json", "update", "--version", "9.9.10"]);
    assert_eq!(e["error"]["kind"], "unavailable", "no such release: {e}");
    let (_, e) = s.err(&["--json", "update", "--version", "../x"]);
    assert_eq!(e["error"]["kind"], "usage", "{e}");
    drop(r);
}

#[test]
fn apc_update_never_takes_a_release_of_another_generation() {
    let mut s = Session::new();
    let r = Releases::new(&s, NEWER, &[&here()]);
    let latest = r.root.join("core/latest.json");
    let breaking = std::fs::read_to_string(&latest).unwrap().replace("\"generation\": 1", "\"generation\": 2");
    std::fs::write(&latest, breaking).unwrap();
    let dir = s.root.join(".local/bin");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(BIN, dir.join("apc")).unwrap(); // never the build under test
    s.bin = dir.join("apc");
    s.env.push(("PATH".into(), "/usr/bin:/bin".into()));
    s.env.push(("APC_RELEASES_URL".into(), r.url.clone()));
    let (_, e) = s.err(&["--json", "update"]);
    assert_eq!(e["error"]["kind"], "refused", "apps built for this generation must keep working: {e}");
    assert!(e["error"]["message"].as_str().unwrap().contains("generation"), "{e}");
    drop(r);
}

#[test]
fn a_machine_of_another_cpu_gets_the_released_build_for_it() {
    let mut odd = Session::new();
    odd.bin = odd.root.join("bin/apc"); // no apc there yet
    std::fs::create_dir_all(odd.root.join("fakebin")).unwrap();
    let other = if std::env::consts::ARCH == "aarch64" { "x86_64" } else { "aarch64" };
    let os = if std::env::consts::OS == "macos" { "Darwin" } else { "Linux" };
    let uname = odd.root.join("fakebin/uname");
    std::fs::write(&uname, format!("#!/bin/sh\necho '{os} {other}'\n")).unwrap();
    std::fs::set_permissions(&uname, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();

    let mut s = Session::new();
    // The "other CPU" build is this binary, so it runs on the fake machine.
    let target = format!("{}-{other}", std::env::consts::OS);
    let r = Releases::new(&s, THIS, &[&target]);
    s.env.push(fake_ssh(&s, &[("odd", &odd)]));
    s.env.push(("APC_RELEASES_URL".into(), r.url.clone()));
    let t = run(&s, &["sh", "-c", &format!("{BIN} machine add odd; echo added-$?; sleep 100")]);
    wait_until("the offer", || text(&s, &t).contains("[Y/n]"));
    s.json(&["send", &t, "y"]);
    wait_until("added", || text(&s, &t).contains("added-0"));
    assert!(odd.root.join(".local/bin/apc").is_file());
    odd.bin = odd.root.join(".local/bin/apc");
    drop(r);
}
