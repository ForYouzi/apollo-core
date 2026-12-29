//! `apollo-core.exe`, and `apc.exe`, another name of the same file.

use super::*;

/// Both names are the build with `mark`, and one file.
pub fn both_names(dir: &Path, mark: &str) {
    let [name, short] = ["apollo-core.exe", "apc.exe"].map(|name| dir.join(name));
    assert!(marked(&name, mark) && marked(&short, mark));
    let links = Command::new("fsutil").args(["hardlink", "list"]).arg(&name).output().unwrap();
    let links = String::from_utf8_lossy(&links.stdout).into_owned();
    assert_eq!(links.lines().filter(|line| line.ends_with(".exe")).count(), 2, "a link, not a copy: {links}");
}

/// What v0.0.1's own update leaves: only the file it knows.
#[test]
fn a_core_that_is_only_called_apc_puts_the_other_name_beside_it() {
    let s = Session::new();
    let exe = installed(&s);
    let dir = exe.parent().unwrap();
    std::fs::remove_file(&exe).unwrap();
    let out = apc_at(&s, &dir.join("apc.exe"), &["ls"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    both_names(dir, "old-build");
    let new = release(&s.root.join("new"), "new-build");
    let out = apc_at(&s, &exe, &["update", "--from", new.to_str().unwrap()]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    both_names(dir, "new-build");
}

/// The installer adds its folder to the account's PATH: taken out again, however the test ends.
struct OwnPath(PathBuf);

impl Drop for OwnPath {
    fn drop(&mut self) {
        let script = format!(
            "$k = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true); \
             $was = [string]$k.GetValue('Path', '', 'DoNotExpandEnvironmentNames'); \
             $now = ($was -split ';' | Where-Object {{ -not $_.StartsWith('{}') }}) -join ';'; \
             if ($now -ne $was) {{ $k.SetValue('Path', $now, $k.GetValueKind('Path')) }}",
            self.0.display()
        );
        let _ = Command::new("powershell.exe").args(["-NoProfile", "-Command", &script]).status();
    }
}

#[test]
fn the_installer_puts_both_names_and_leaves_another_program_alone() {
    let s = Session::new();
    let _path = OwnPath(s.root.clone());
    let release = release(&s.root.join("release"), "new");
    let zip = s.root.join("core.zip");
    let tar = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\tar.exe");
    let mut pack = Command::new(&tar);
    pack.args(["-a", "-cf"]).arg(&zip).arg("-C").arg(release.parent().unwrap()).args([
        "apollo-core.exe",
        "apc.exe",
        "conpty",
    ]);
    assert!(pack.status().unwrap().success());
    let install = |dir: &Path| {
        // The installer removes itself and the zip when done: copies.
        let (script, zip_copy) = (s.root.join("install.ps1"), s.root.join("copy.zip"));
        std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/../../distribution/install.ps1"), &script).unwrap();
        std::fs::copy(&zip, &zip_copy).unwrap();
        let mut cmd = cmd_at(Path::new("powershell.exe"), &s.name, &s.root);
        cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]).arg(&script).arg(&zip_copy);
        cmd.env("APC_INSTALL_DIR", dir).output().unwrap()
    };
    // Again, and with a link gone: it is repaired.
    let dir = s.root.join("ours");
    for gone in [None, Some("apc.exe"), Some("apollo-core.exe")] {
        if let Some(name) = gone {
            // Moved: Windows removes no name of a file that a holder may still run.
            std::fs::rename(dir.join(name), s.root.join(format!("gone {name}"))).unwrap();
        }
        let out = install(&dir);
        assert!(out.status.success(), "{gone:?}: {out:?}");
        both_names(&dir, "new");
    }

    // They answer `--version` with something else, and exit with 0.
    let other = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\hostname.exe");
    for name in ["apollo-core.exe", "apc.exe"] {
        let dir = s.root.join(format!("theirs {name}"));
        std::fs::create_dir(&dir).unwrap();
        std::fs::copy(&other, dir.join(name)).unwrap();
        let out = install(&dir);
        assert_eq!(std::fs::read(dir.join(name)).unwrap(), std::fs::read(&other).unwrap());
        if name == "apollo-core.exe" {
            assert!(!out.status.success(), "{out:?}");
            assert!(String::from_utf8_lossy(&out.stderr).contains("another"), "{out:?}");
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "nothing added");
        } else {
            assert!(out.status.success(), "{out:?}");
            let said = String::from_utf8_lossy(&out.stdout).into_owned();
            assert_eq!(said.lines().filter(|line| line.contains("another program")).count(), 1, "{said}");
            assert!(marked(&dir.join("apollo-core.exe"), "new"));
        }
    }
}
