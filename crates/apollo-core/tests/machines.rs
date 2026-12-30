#![cfg(unix)] // Windows: tests/windows.rs

mod common;

use common::*;
use serde_json::json;

#[test]
fn a_machine_is_added_renamed_kept_and_forgotten() {
    let rohan = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    let peer = rohan.json(&["server", "status"])["core"]["id"].clone();

    let added = s.json(&["machine", "add", "can@rohan"]);
    assert_eq!((&added["name"], &added["id"], &added["target"]), (&json!("rohan"), &peer, &json!("can@rohan")));
    assert_eq!((&added["via"], &added["temporary"]), (&json!(false), &json!(false)), "ssh, kept: {added}");

    s.json(&["machine", "rename", "rohan", "vps"]);
    s.apc(&["server", "restart"]);
    let machines = s.json(&["machine", "ls"])["machines"].clone();
    assert_eq!((machines[0]["name"].as_str(), machines.as_array().unwrap().len()), (Some("vps"), 1), "{machines}");

    s.json(&["machine", "rm", "vps"]);
    assert_eq!(s.json(&["machine", "ls"])["machines"], json!([]));
}

#[test]
fn long_host_labels_get_short_names_and_numbered_collisions() {
    let first = Session::new();
    let second = Session::new();
    let third = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("node-07", &first), ("node-08", &second), ("node-09", &third)]));
    for (host, expected) in [
        ("alice@build-runner-staging-eu-west-3-node-07.example.com", "build-runner-staging-eu-west-3-n"),
        ("alice@build-runner-staging-eu-west-3-node-08.example.com", "build-runner-staging-eu-west-3-2"),
        ("alice@build-runner-staging-eu-west-3-node-09.example.com", "build-runner-staging-eu-west-3-3"),
    ] {
        let added = s.json(&["machine", "add", host, "--session", "test"]);
        assert_eq!(added["name"], expected, "{added}");
        assert_eq!(added["target"], host, "the connection target is never truncated");
        assert_eq!(added["session"], "test");
    }
    assert_eq!(s.json(&["machine", "ls"])["machines"].as_array().unwrap().len(), 3);
    let (_, error) = s.err(&["--json", "machine", "add", "other", "--name", "build-runner-staging-eu-west-3-n"]);
    assert_eq!(error["error"]["kind"], "name_taken", "explicit names still reject collisions");
}

#[test]
fn concurrent_machine_adds_allocate_names_from_the_registered_machines() {
    let first = Session::new();
    let second = Session::new();
    let mut s = Session::new();
    let (_, ssh) = fake_ssh(&s, &[("node-07", &first), ("node-08", &second)]);
    let gate = s.root.join("gated-ssh");
    std::fs::write(
        &gate,
        format!(
            "#!/bin/sh\ntouch {root}/\"$1\"\nwhile [ ! -e {root}/release ]; do sleep 0.02; done\nexec {ssh} \"$@\"\n",
            root = s.root.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gate, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    s.env.push(("APC_SSH".into(), gate.display().to_string()));
    let hosts = ["build-runner-staging-eu-west-3-node-07", "build-runner-staging-eu-west-3-node-08"];
    let children: Vec<_> = hosts
        .iter()
        .map(|host| {
            s.cmd()
                .args(["--json", "machine", "add", host])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    wait_until("both adds connecting", || hosts.iter().all(|host| s.root.join(host).exists()));
    touch(&s, "release");
    let mut names: Vec<_> = children
        .into_iter()
        .map(|child| {
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()["name"].as_str().unwrap().to_string()
        })
        .collect();
    names.sort();
    assert_eq!(names, ["build-runner-staging-eu-west-3-2", "build-runner-staging-eu-west-3-n"]);
}

#[test]
fn a_windows_shell_with_sh_on_path_retries_the_native_line() {
    let rohan = Session::new();
    let mut s = Session::new();
    let (_, ssh) = fake_ssh(&s, &[("rohan", &rohan)]);
    let wrapper = s.root.join("msys-ssh");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\ncase \"$2\" in sh\\ *) exit 0;; esac\nexec {ssh} rohan '{} connect'\n",
            rohan.bin.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    s.env.push(("APC_SSH".into(), wrapper.display().to_string()));
    let peer = rohan.json(&["server", "status"])["core"]["id"].clone();
    let added = s.json(&["machine", "add", "windows-msys"]);
    assert_eq!(added["id"], peer, "{added}");
    s.json(&["machine", "rm", "windows-msys"]);
}

#[test]
fn powershell_with_git_sh_retries_after_a_mangled_script() {
    let rohan = Session::new();
    let mut s = Session::new();
    let (_, ssh) = fake_ssh(&s, &[("rohan", &rohan)]);
    let wrapper = s.root.join("powershell-ssh");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\ncase \"$2\" in sh\\ *) echo \"is: -c: line 2: syntax error: unexpected end of file from '{{' command on line 1\" >&2; exit 2;; esac\nexec {ssh} rohan '{} connect'\n",
            rohan.bin.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    s.env.push(("APC_SSH".into(), wrapper.display().to_string()));
    let added = s.json(&["machine", "add", "windows-powershell"]);
    assert_eq!(added["id"], rohan.json(&["server", "status"])["core"]["id"], "{added}");
    s.json(&["machine", "rm", "windows-powershell"]);
}

#[test]
fn localized_windows_shells_connect_to_an_installed_core() {
    for (error, code) in [
        ("'sh' 不是內部或外部命令、可執行的程式或批次檔。", 9009),
        ("sh : 無法辨識 'sh' 詞彙是否為 Cmdlet、函數、指令檔或可執行程式的名稱。", 1),
        ("Der Befehl 'sh' ist entweder falsch geschrieben oder konnte nicht gefunden werden.", 9009),
    ] {
        let rohan = Session::new();
        let mut s = Session::new();
        let (_, ssh) = fake_ssh(&s, &[("rohan", &rohan)]);
        let wrapper = s.root.join("localized-ssh");
        std::fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\ncase \"$2\" in sh\\ *) cat >&2 <<'ERROR'\n{error}\nERROR\nexit {code};; esac\nexec {ssh} rohan '{} connect'\n",
                rohan.bin.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&wrapper, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        s.env.push(("APC_SSH".into(), wrapper.display().to_string()));
        let added = s.json(&["machine", "add", "localized-windows"]);
        assert_eq!(added["id"], rohan.json(&["server", "status"])["core"]["id"], "{added}");
        s.json(&["machine", "rm", "localized-windows"]);
    }
}

#[test]
fn a_missing_unix_core_does_not_try_the_windows_line() {
    let mut s = Session::new();
    let wrapper = s.root.join("missing-unix-ssh");
    let calls = s.root.join("calls");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\necho call >> '{}'\necho 'apollo-core is not installed here' >&2\nexit 127\n",
            calls.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    s.env.push(("APC_SSH".into(), wrapper.display().to_string()));
    let (_, missing) = s.err(&["--json", "machine", "add", "unix-no-core"]);
    assert_eq!(missing["error"]["kind"], "apc_missing", "{missing}");
    assert_eq!(std::fs::read_to_string(calls).unwrap(), "call\n");
}

#[test]
fn an_ssh_connection_failure_does_not_try_the_windows_line() {
    for via in [false, true] {
        let mut s = Session::new();
        let wrapper = s.root.join("offline-ssh");
        let calls = s.root.join("calls");
        std::fs::write(
            &wrapper,
            format!("#!/bin/sh\necho call >> '{}'\necho 'Connection timed out' >&2\nexit 255\n", calls.display()),
        )
        .unwrap();
        std::fs::set_permissions(&wrapper, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let wrapper = wrapper.display().to_string();
        let args = if via {
            vec!["--json", "machine", "add", "--via", &wrapper, "--name", "offline"]
        } else {
            s.env.push(("APC_SSH".into(), wrapper));
            vec!["--json", "machine", "add", "offline"]
        };
        let (_, error) = s.err(&args);
        assert_eq!(error["error"]["kind"], "unreachable", "{error}");
        assert!(error["error"]["message"].as_str().unwrap().ends_with("Connection timed out"), "{error}");
        assert_eq!(std::fs::read_to_string(calls).unwrap(), "call\n", "via={via}: dial only once");
    }
}

#[test]
fn a_windows_probe_keeps_a_native_protocol_mismatch() {
    let mut s = Session::new();
    let wrapper = s.root.join("incompatible-ssh");
    std::fs::write(&wrapper, "#!/bin/sh\ncase \"$2\" in sh\\ *) exit 0;; esac\nprintf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"data\":{\"kind\":\"unsupported_generation\"}}}'\n").unwrap();
    std::fs::set_permissions(&wrapper, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    s.env.push(("APC_SSH".into(), wrapper.display().to_string()));
    let (_, error) = s.err(&["--json", "machine", "add", "old-windows"]);
    assert_eq!(error["error"]["kind"], "incompatible", "{error}");
}

#[test]
fn a_windows_probe_keeps_native_core_errors() {
    let mut s = Session::new();
    let wrapper = s.root.join("unavailable-ssh");
    std::fs::write(&wrapper, "#!/bin/sh\ncase \"$2\" in sh\\ *) exit 0;; esac\nprintf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"message\":\"native startup failed\",\"data\":{\"kind\":\"unavailable\"}}}'\n").unwrap();
    std::fs::set_permissions(&wrapper, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    s.env.push(("APC_SSH".into(), wrapper.display().to_string()));
    let (_, error) = s.err(&["--json", "machine", "add", "unavailable-windows"]);
    assert_eq!(error["error"]["kind"], "unavailable", "{error}");
    assert_eq!(error["error"]["message"], "native startup failed", "{error}");
}

#[test]
fn a_windows_machine_with_git_sh_installs_the_native_build_when_missing() {
    const GIT_SH: &str = "git sh";
    for (uname, sh_error, sh_code, missing_error) in [
        // Its sshd uses Git's sh: that finds core once it is there, and a line for cmd only opens one.
        ("MINGW64_NT-10.0 x86_64", "apollo-core is not installed here", 127, GIT_SH),
        ("MINGW64_NT-10.0 x86_64", "", 0, "is not recognized"),
        ("MSYS_NT-10.0 x86_64", "", 0, "is not recognized"),
        ("", "'sh' 不是內部或外部命令、可執行的程式或批次檔。", 9009, "系統找不到指定的路徑。"),
        ("", "sh : 無法辨識 'sh' 詞彙是否為 Cmdlet、函數、指令檔或可執行程式的名稱。", 1, "系統找不到指定的路徑。"),
        (
            "",
            "Der Befehl 'sh' konnte nicht gefunden werden.",
            9009,
            "Das System kann den angegebenen Pfad nicht finden.",
        ),
    ] {
        let rohan = Session::new();
        let mut s = Session::new();
        let (_, ssh) = fake_ssh(&s, &[("rohan", &rohan)]);
        let bin = s.root.join("bin");
        std::fs::create_dir(&bin).unwrap();
        let releases = s.root.join(format!("releases/core/{}", env!("CARGO_PKG_VERSION")));
        std::fs::create_dir_all(&releases).unwrap();
        std::fs::write(releases.join("windows.zip"), b"windows test build").unwrap();
        std::fs::write(
            releases.join("manifest.json"),
            json!({
                "version": env!("CARGO_PKG_VERSION"), "generation": 1,
                "targets": {"windows-x86_64": {
                    "url": format!("file://{}/windows.zip", releases.display()),
                    "sha256": "2ab258378fc8f9fb3de76603fe051843b98403eb35246087e05a6912ab85b88d"
                }}
            })
            .to_string(),
        )
        .unwrap();
        let wrapper = bin.join("ssh");
        std::fs::write(&wrapper, format!(r#"#!/bin/sh
[ '{missing_error}' = '{GIT_SH}' ] && case "$2" in
  cmd\ *) echo 'Microsoft Windows [Version 10.0.26100.1]'; exec cat > /dev/null;;
  *\\*) exit 127;;
  sh\ *) [ -f '{root}/installed' ] && exec {ssh} rohan '{core} connect';;
esac
case "$2" in
  sh\ *) cat >&2 <<'ERROR'
{sh_error}
ERROR
    exit {sh_code};;
  'uname -sm') [ -n '{uname}' ] || {{ echo '無法辨識 uname' >&2; exit 1; }}; echo '{uname}'; exit 0;;
  'cmd /d /c "echo apollo-core-windows"') echo apollo-core-windows; exit 0;;
  powershell\ *--version) echo 'apollo-core test'; exit 0;;
  powershell\ *) [ -f '{root}/copied' ] || exit 1; touch '{root}/installed'; exit 0;;
  *--version) echo 'apollo-core test'; exit 0;;
esac
if [ ! -f '{root}/installed' ]; then
  case "$2" in
    'cmd /d /c '*"if exist "*"apollo-core is not installed here"*"exit /b 127"*) echo 'apollo-core is not installed here' >&2; exit 127;;
  esac
  echo '{missing_error}' >&2
  exit 1
fi
exec {ssh} rohan '{core} connect'
"#, root = s.root.display(), core = rohan.bin.display())).unwrap();
        let scp = bin.join("scp");
        std::fs::write(
            &scp,
            format!(
                r#"#!/bin/sh
for arg do
  case "$arg" in
    */apc-install.zip) [ "$(cat "$arg")" = 'windows test build' ] || exit 1; zip=yes;;
    */apc-install.ps1) [ -s "$arg" ] || exit 1; script=yes;;
  esac
done
[ "$zip:$script" = yes:yes ] || exit 1
touch '{root}/copied'
"#,
                root = s.root.display()
            ),
        )
        .unwrap();
        for file in [&wrapper, &scp] {
            std::fs::set_permissions(file, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        }
        s.env.push(("PATH".into(), format!("{}:{}", bin.display(), std::env::var("PATH").unwrap())));
        s.env.push(("APC_SSH".into(), wrapper.display().to_string()));
        s.env.push(("APC_RELEASES_URL".into(), format!("file://{}", s.root.join("releases").display())));
        let (_, missing) = s.err(&["--json", "machine", "add", "windows-msys"]);
        assert_eq!(missing["error"]["kind"], "apc_missing", "{missing}");
        let added = s.json(&["machine", "add", "windows-msys", "--install"]);
        assert_eq!(added["id"], rohan.json(&["server", "status"])["core"]["id"], "{added}");
        assert!(s.root.join("installed").exists(), "the native installer ran");
        s.json(&["machine", "rm", "windows-msys"]);
    }
}

#[test]
fn a_failed_windows_probe_keeps_the_original_posix_error() {
    let mut s = Session::new();
    let wrapper = s.root.join("closed-ssh");
    std::fs::write(
        &wrapper,
        "#!/bin/sh\ncase \"$2\" in sh\\ *) exit 0;; esac\necho 'Windows retry error' >&2; exit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    s.env.push(("APC_SSH".into(), wrapper.display().to_string()));
    let (_, error) = s.err(&["--json", "machine", "add", "posix"]);
    assert_eq!(error["error"]["kind"], "unreachable", "{error}");
    assert!(error["error"]["message"].as_str().unwrap().ends_with("the connection closed"), "{error}");
    assert!(!error.to_string().contains("Windows retry error"), "{error}");
}

#[test]
fn a_machine_shows_and_keeps_what_its_line_last_saw() {
    // Updated there since it was added (apc machine update, or by hand).
    let rohan = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.json(&["machine", "add", "rohan"]);
    s.apc(&["server", "stop"]);
    let saved = s.root.join("state/apollo-core/test/machines.json");
    let kept = || serde_json::from_slice::<serde_json::Value>(&std::fs::read(&saved).unwrap()).unwrap()[0].clone();
    let now = kept();
    let mut other_shell = now["facts"].clone();
    other_shell["shell"] = json!("/bin/dash-or-so");
    // One of them changed, or both: a core that starts while the machine is away knows what was seen last.
    for (field, old) in [("version", json!("0.0.1")), ("facts", json!(null)), ("facts", other_shell)] {
        s.apc(&["server", "stop"]);
        let mut stale = now.clone();
        stale[field] = old;
        std::fs::write(&saved, json!([stale]).to_string()).unwrap();
        wait_until("refreshed", || s.json(&["machine", "ls"])["machines"][0][field] == now[field]);
        wait_until("kept", || kept()[field] == now[field]);
    }
}

#[test]
fn another_session_on_the_same_box_is_another_machine() {
    let rohan = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    let first = s.json(&["machine", "add", "rohan"]);
    let other = s.json(&["machine", "add", "rohan", "--session", "scratch", "--name", "rohan-scratch"]);
    s.json(&["machine", "rm", "rohan-scratch"]); // else its line starts that core again
    // A dial already on its way when the machine was removed can still start
    // that core (the fake ssh's `apc connect` outlives it): stop until none comes back.
    let stop = || {
        let out = rohan.cmd().env("APC_SESSION", "scratch").args(["server", "stop"]).output().unwrap();
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()["stopped"] == true
    };
    wait_until("no scratch core comes back", || {
        stop();
        std::thread::sleep(std::time::Duration::from_millis(300));
        !stop()
    });
    assert_ne!(other["id"], first["id"]);
    assert_eq!(other["session"], "scratch");
}

#[test]
fn interactive_add_uses_the_same_ssh_target_for_login_and_install() {
    let mut bare = Session::new();
    bare.bin = bare.root.join("bin/apc");
    let mut s = Session::new();
    let (_, ssh) = fake_ssh(&s, &[("bare", &bare)]);
    let wrapper =
        executable(&s, &format!("#!/bin/sh\n[ \"$1\" = ssh://can@bare:2222 ] || exit 255\nexec {ssh} \"$@\"\n"));
    s.env.push(("APC_SSH".into(), wrapper));
    let t = run(&s, &["sh", "-c", &format!("{BIN} machine add can@bare:2222 --install; echo added-$?; sleep 100")]);
    wait_until("interactive add finished", || text(&s, &t).contains("added-"));
    let screen = text(&s, &t);
    assert!(screen.contains("added-0"), "{screen}");
    assert_eq!(s.json(&["machine", "ls"])["machines"][0]["target"], "ssh://can@bare:2222");
    bare.bin = bare.root.join(".local/bin/apc");
    assert!(bare.bin.exists(), "installed through the normalized target");
}

#[test]
fn a_box_that_asks_for_a_code_is_added_from_a_terminal() {
    let rohan = Session::new();
    let mut s = Session::new();
    let (_, ssh) = fake_ssh(&s, &[("rohan", &rohan)]);
    let attempts = s.root.join("ssh-attempts");
    let wrapper = executable(&s, &format!("#!/bin/sh\necho dial >> {}\nexec {ssh} \"$@\"\n", attempts.display()));
    s.env.push(("APC_SSH".into(), wrapper));
    s.env.push(("APC_RECONNECT_MS".into(), "100".into()));
    let (_, piped) = s.err(&["--json", "machine", "add", "otp-rohan"]);
    assert_eq!(piped["error"]["kind"], "needs_login", "{piped}");

    let t = run(&s, &["sh", "-c", &format!("{BIN} machine add otp-rohan; echo added-$?; sleep 100")]);
    wait_until("the code prompt", || text(&s, &t).contains("Verification code:"));
    s.json(&["send", &t, "123456"]);
    wait_until("added", || text(&s, &t).contains("added-0"));
    assert_eq!(s.json(&["machine", "ls"])["machines"][0]["name"], "otp-rohan");

    // The login lapses and the line drops: the line waits for a person.
    // (Connected first: the line's first dial is what starts apc there.)
    wait_until("connected", || s.json(&["machine", "ls"])["machines"][0]["state"] == "connected");
    std::fs::remove_file(s.root.join("otp-ok")).unwrap();
    rohan.apc(&["server", "restart"]);
    wait_until("needs login", || s.json(&["machine", "ls"])["machines"][0]["state"] == "needs_login");
    let before = std::fs::read_to_string(&attempts).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(600));
    assert_eq!(std::fs::read_to_string(&attempts).unwrap(), before, "authentication must not retry rapidly");
    let t = run(&s, &["sh", "-c", &format!("{BIN} machine login otp-rohan; sleep 100")]);
    wait_until("the code prompt", || text(&s, &t).contains("Verification code:"));
    s.json(&["send", &t, "123456"]);
    wait_until("the line back at once", || text(&s, &t).contains("logged in to otp-rohan: connected"));
}

#[test]
fn a_box_without_apc_gets_this_one_when_you_say_yes() {
    let mut bare = Session::new();
    bare.bin = bare.root.join("bin/apc"); // nothing there: no apc on that box
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("bare", &bare)]));
    let (_, piped) = s.err(&["--json", "machine", "add", "bare"]);
    assert_eq!(piped["error"]["kind"], "apc_missing");
    assert!(piped["error"]["hint"].as_str().unwrap().contains("in a terminal"), "{piped}");

    let t = run(&s, &["sh", "-c", &format!("{BIN} machine add bare; echo added-$?; sleep 100")]);
    wait_until("the offer", || text(&s, &t).contains("[Y/n]"));
    s.json(&["send", &t, "y"]);
    // The whole program is copied, checked by the system at its first start, and started as a core.
    wait_until_for("added", std::time::Duration::from_secs(60), || text(&s, &t).contains("added-0"));
    bare.bin = bare.root.join(".local/bin/apc");
    assert!(bare.bin.exists(), "installed");
    wait_until("connected", || s.json(&["machine", "ls"])["machines"][0]["state"] == "connected");

    let before = bare.json(&["server", "status"])["pid"].clone();
    let updated = s.json(&["machine", "update", "bare"]);
    assert!(updated["version"].as_str().is_some_and(|v| v.starts_with("apollo-core ")), "{updated}");
    assert_ne!(bare.json(&["server", "status"])["pid"], before, "its core restarted on the new binary");
    wait_until("connected again", || s.json(&["machine", "ls"])["machines"][0]["state"] == "connected");

    // Another program took the name there since: it stays.
    bare.bin = bare.root.join(".local/bin/apollo-core");
    let ours = bare.root.join("ours");
    std::fs::rename(&bare.bin, &ours).unwrap();
    std::fs::write(&bare.bin, "#!/bin/sh\necho apc 9.9.9\necho of another kind\n").unwrap();
    std::fs::set_permissions(&bare.bin, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let refusal = || s.err(&["--json", "machine", "update", "bare"]).1["error"]["message"].as_str().unwrap().to_owned();
    assert!(refusal().contains("another program"), "{}", refusal());
    assert!(std::fs::read_to_string(&bare.bin).unwrap().ends_with("another kind\n"));
    // So does a newer one of ours, and a link to a place that isn't there now.
    std::fs::write(&bare.bin, "#!/bin/sh\necho apollo-core 99.0.0\n").unwrap();
    assert!(refusal().contains("99.0.0, newer"), "{}", refusal());
    std::fs::remove_file(&bare.bin).unwrap();
    std::os::unix::fs::symlink("/nowhere/apc", &bare.bin).unwrap();
    assert!(refusal().contains("another program"), "{}", refusal());
    assert!(bare.bin.is_symlink());
    std::fs::rename(ours, &bare.bin).unwrap();
}

#[test]
fn a_machine_reached_through_any_command_works_like_one_over_ssh() {
    let rohan = Session::new();
    let mut bare = Session::new();
    bare.bin = bare.root.join("bin/apc"); // no apc there
    let s = Session::new();
    // The fake ssh stands in for a provider's own command; apc's ssh is not involved.
    let (_, command) = fake_ssh(&s, &[("rohan", &rohan), ("bare", &bare)]);
    let via = format!("{command} rohan");
    let (_, nameless) = s.err(&["--json", "machine", "add", "--via", &via]);
    assert_eq!(nameless["error"]["kind"], "invalid_params", "{nameless}");

    let added = s.json(&["machine", "add", "--via", &via, "--name", "box", "--hidden"]);
    let reach = |m: &serde_json::Value| (m["target"].clone(), m["via"].clone(), m["temporary"].clone());
    assert_eq!(reach(&added), (json!(via), json!(true), json!(true)), "{added}");
    let out = s.apc(&["exec", "--on", "box", "echo", "hi there"]);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hi there\n");
    s.apc(&["server", "restart"]);
    wait_until("back, as it was", || {
        let m = s.json(&["machine", "ls"])["machines"][0].clone();
        m["state"] == "connected" && reach(&m) == reach(&added)
    });

    // Some connection wrappers collapse all remote failures to exit code 1.
    // A box without apc still gets this one through that command; --install approves the copy.
    let bare_via = format!("f() {{ {command} bare \"$@\" || exit 1; }}; f");
    let (_, missing) = s.err(&["--json", "machine", "add", "--via", &bare_via, "--name", "bare"]);
    assert_eq!(missing["error"]["kind"], "apc_missing", "{missing}");
    s.json(&["machine", "add", "--via", &bare_via, "--name", "bare", "--install"]);
    bare.bin = bare.root.join(".local/bin/apc"); // so it is stopped at the end
    assert!(bare.bin.exists());
    s.json(&["machine", "rm", "box"]);
}

#[test]
fn a_login_banner_does_not_get_in_the_way() {
    let rohan = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.json(&["machine", "add", "noisy-rohan"]);
}

#[test]
fn a_login_counts_when_the_shell_startup_there_ends_non_zero() {
    let rohan = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    let t = run(&s, &["sh", "-c", &format!("{BIN} machine add rc-rohan; echo added-$?; sleep 100")]);
    wait_until("interactive add finished", || text(&s, &t).contains("added-"));
    let screen = text(&s, &t);
    assert!(screen.contains("added-0"), "{screen}");
}

#[test]
fn adding_says_what_went_wrong_and_saves_nothing() {
    let rohan = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan), ("self", &s)]));
    s.json(&["machine", "add", "rohan"]);
    let kind = |args: &[&str]| s.err(&[&["--json", "machine"], args].concat()).1["error"]["kind"].clone();

    assert_eq!(kind(&["add", "noapc"]), "apc_missing");
    let (_, down) = s.err(&["--json", "machine", "add", "down"]);
    assert_eq!(down["error"]["kind"], "unreachable");
    assert!(down["error"]["message"].as_str().unwrap().contains("Could not resolve"), "{down}");
    assert_eq!(kind(&["add", "self"]), "invalid_params");
    assert_eq!(kind(&["add", "rohan"]), "already_added");
    assert_eq!(kind(&["add", "rohan", "--name", "again"]), "already_added");
    // The same core reached at another address: a copy of rohan's disk.
    let (_, copy) = s.err(&["--json", "machine", "add", "can@rohan-copy", "--name", "copy"]);
    assert!(copy["error"]["message"].as_str().unwrap().contains("looks like a copy of rohan"), "{copy}");
    for bad in ["Rohan", "t7", "a b", "-x", ""] {
        assert_eq!(kind(&["add", "rohan", &format!("--name={bad}")]), "invalid_params", "{bad:?}");
    }
    assert_eq!(kind(&["rename", "nope", "x"]), "machine_unknown");
    assert_eq!(kind(&["rm", "nope"]), "machine_unknown");
    assert_eq!(s.json(&["machine", "ls"])["machines"].as_array().unwrap().len(), 1);
}

#[test]
fn a_machine_whose_core_was_newer_when_last_seen_is_not_set_back() {
    let mut s = Session::new();
    s.env.push(("APC_SSH".into(), "/usr/bin/false".into()));
    let state = s.root.join("state/apollo-core/test");
    std::fs::create_dir_all(&state).unwrap();
    let newer =
        json!([{"name": "box", "target": "box", "session": null, "id": "x", "host": "box", "version": "99.0.0"}]);
    std::fs::write(state.join("machines.json"), newer.to_string()).unwrap();
    let (_, e) = s.err(&["--json", "machine", "update", "box"]);
    assert_eq!(e["error"]["kind"], "refused", "{e}");
    assert!(e["error"]["message"].as_str().unwrap().contains("99.0.0"), "{e}");
}

/// Pauses rohan while a call that takes it waits: what both answer.
fn pause_while(s: &Session, method: &str, params: serde_json::Value) -> (serde_json::Value, serde_json::Value) {
    let mut c = framed::Framed::open(s);
    let call = json!({"id": "waits", "method": method, "params": params});
    c.send(0, apollo_core::wire::DATA, call.to_string().as_bytes());
    let paused = c.call("machine.disconnect", json!({"machine": "rohan"}));
    let answer = c.stash.pop_front().or_else(|| c.read(std::time::Duration::from_secs(10)));
    let (_, _, answer) = answer.expect("an answer to the call that waits");
    (paused["result"].clone(), serde_json::from_slice(&answer).unwrap())
}

#[test]
fn a_paused_machine_is_left_alone_until_it_is_connected_again() {
    let rohan = Session::new();
    let mut s = Session::new();
    s.env.push(gated_ssh(&s, &[("rohan", &rohan)], "never"));
    s.env.push(("APC_RECONNECT_MS".into(), "50".into()));
    let added = s.json(&["machine", "add", "rohan"]);
    let t = run(&s, &["--on", "rohan", "cat"]);
    let pid = get(&s, &t)["pid"].clone();
    let mut viewer = framed::Viewer::attach(&s, &t, 80, 24, json!({}));

    // A pause that can't be saved is none.
    let saved = s.root.join("state/apollo-core/test/machines.json");
    std::fs::rename(&saved, s.root.join("saved")).unwrap();
    std::fs::create_dir_all(saved.join("in-the-way")).unwrap();
    let (_, error) = s.err(&["--json", "machine", "disconnect", "rohan"]);
    assert_eq!((&error["error"]["kind"], machine_state(&s)), (&json!("internal"), json!("connected")), "{error}");
    std::fs::remove_dir_all(&saved).unwrap();
    std::fs::rename(s.root.join("saved"), &saved).unwrap();

    let there = json!({"terminal": t, "timeout": 100});
    let (paused, wait) = pause_while(&s, "terminal.wait", there);
    assert_eq!(wait["error"]["data"]["kind"], "unavailable", "now and not at its timeout: {wait}");
    assert_eq!((&paused["state"], &paused["id"]), (&json!("disconnected"), &added["id"]), "{paused}");
    viewer.until("the viewer's end", |v| v.closed.is_some());
    assert_eq!(viewer.closed, Some(json!({"reason": "disconnected"})));
    assert_eq!(s.json(&["ls"])["terminals"], json!([]));
    let (_, error) = s.err(&["--json", "get", &t]);
    assert_eq!(error["error"]["kind"], "unavailable", "{error}");
    assert_eq!(error["error"]["hint"], "apc machine connect rohan", "{error}");
    assert_eq!(s.json(&["machine", "disconnect", "rohan"])["state"], "disconnected", "twice is fine");

    s.apc(&["server", "restart"]);
    let before = dials(&s).len();
    assert_eq!(machine_state(&s), "disconnected");
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert_eq!(dials(&s).len(), before, "not dialed after a restart of core");

    s.json(&["machine", "rename", "rohan", "vps"]);
    assert_eq!(s.json(&["machine", "connect", "vps"])["state"], "connected");
    assert_eq!(get(&s, &t.replace("rohan", "vps"))["pid"], pid, "it kept running there");
    s.apc(&["server", "restart"]);
    wait_until("the end of the pause is kept too", || machine_state(&s) == "connected");

    s.json(&["machine", "disconnect", "vps"]);
    s.json(&["machine", "rm", "vps"]);
    assert_eq!(s.json(&["machine", "ls"])["machines"], json!([]));
    assert_eq!(s.err(&["--json", "machine", "disconnect", "vps"]).1["error"]["kind"], "machine_unknown");
}

#[test]
fn a_pause_while_a_dial_is_on_its_way_leaves_no_line() {
    let rohan = Session::new();
    let mut s = Session::new();
    s.env.push(gated_ssh(&s, &[("rohan", &rohan)], "*"));
    s.json(&["machine", "add", "rohan"]);
    wait_until("connected", || machine_state(&s) == "connected");
    touch(&s, "hold");
    rohan.apc(&["server", "stop"]);
    wait_until("dialing", || s.root.join("held").exists());
    let (paused, exec) = pause_while(&s, "machine.exec", json!({"on": "rohan", "argv": ["true"]}));
    assert_eq!(paused["state"], "disconnected", "{paused}");
    assert_eq!(exec["error"]["data"]["kind"], "unavailable", "who waits for the line hears of it: {exec}");
    wait_until("the dial's end", || dials(&s).iter().all(|pid| !pid_alive(*pid)));
    std::fs::remove_file(s.root.join("hold")).unwrap();
    assert_eq!(machine_state(&s), "disconnected");
}

#[test]
fn a_subscriber_that_asks_hears_every_change_of_a_machine() {
    let rohan = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.env.push(("APC_RECONNECT_MS".into(), "50".into()));
    s.json(&["server", "status"]);
    let (mut asked, mut others) = (s.connect(), s.connect());
    let snapshot = asked.call(1, "events.subscribe", json!({"machines": true}))["result"].clone();
    assert_eq!(snapshot["machines"], json!([]), "{snapshot}");
    let snapshot = others.call(1, "events.subscribe", json!({}))["result"].clone();
    assert!(snapshot.get("machines").is_none(), "{snapshot}");

    let id = s.json(&["machine", "add", "rohan"])["id"].clone();
    let mut heard = machine_events(&mut asked, |m| m["state"] == "connected");
    touch(&s, "down");
    rohan.apc(&["server", "stop"]);
    heard.extend(machine_events(&mut asked, |m| m["state"] == "unreachable"));
    std::fs::remove_file(s.root.join("down")).unwrap();
    heard.extend(machine_events(&mut asked, |m| m["state"] == "connected"));
    s.json(&["machine", "disconnect", "rohan"]);
    let now = s.connect().call(1, "events.subscribe", json!({"machines": true}))["result"]["machines"].clone();
    assert_eq!(now, s.json(&["machine", "ls"])["machines"], "as machine.list gives them");
    s.json(&["machine", "rename", "rohan", "vps"]);
    s.json(&["machine", "rm", "vps"]);
    heard.extend(machine_events(&mut asked, |m| m["removed"] == true));

    let states = ["connecting", "connected", "connecting", "unreachable", "connected", "disconnected"];
    let mut expected: Vec<_> = states.iter().map(|s| json!(s)).collect();
    expected.push(json!(null));
    assert_eq!(changes(&heard, "state"), expected, "{heard:?}");
    assert_eq!(changes(&heard, "name"), [json!("rohan"), json!("vps")]);
    assert_eq!(heard[heard.len() - 2]["data"]["state"], "disconnected", "renamed while paused: {heard:?}");
    assert_eq!(heard[heard.len() - 1]["data"], json!({"name": "vps", "id": id, "removed": true}));

    run(&s, &["cat"]);
    next_event(&mut others, |m| {
        assert_ne!(m["params"]["type"], "machine", "{m}");
        m["params"]["type"] == "created"
    });
}

/// `fake_ssh` that keeps what core sends over it.
fn listening_ssh(s: &Session, hosts: &[(&str, &Session)]) -> (String, String) {
    let (_, ssh) = fake_ssh(s, hosts);
    ("APC_SSH".into(), executable(s, &format!("#!/bin/sh\ntee -a {}/sent | {ssh} \"$@\"\n", s.root.display())))
}

/// How many calls of `method` went over it.
fn passed(s: &Session, method: &str) -> usize {
    let sent = std::fs::read(s.root.join("sent")).unwrap_or_default();
    String::from_utf8_lossy(&sent).matches(&format!("\"{method}\"")).count()
}

#[test]
fn a_wait_asked_again_after_a_reconnect_still_knows_its_output() {
    let rohan = Session::new();
    let mut s = Session::new();
    s.env.push(listening_ssh(&s, &[("rohan", &rohan)]));
    s.env.push(("APC_RECONNECT_MS".into(), "50".into()));
    s.json(&["machine", "add", "rohan"]);
    let t = run(&s, &["--on", "rohan", "sh", "-c", &script(&rohan, "w go; echo READY; cat")]);
    let mut c = framed::Framed::open(&s);
    let wait =
        json!({"id": "waits", "method": "terminal.wait", "params": {"terminal": t, "output": "READY", "timeout": 100}});
    c.send(0, apollo_core::wire::DATA, wait.to_string().as_bytes());
    wait_until("the wait is there", || passed(&s, "terminal.wait") == 1);
    rohan.apc(&["server", "restart"]);
    wait_until("it is asked again", || passed(&s, "terminal.wait") == 2);
    get(&s, &t); // answered after it on the same line
    touch(&rohan, "go");
    let (_, _, answer) = c.read(std::time::Duration::from_secs(10)).expect("the output ends it");
    let answer: serde_json::Value = serde_json::from_slice(&answer).unwrap();
    assert_eq!((&answer["result"]["ended"], &answer["result"]["reason"]), (&json!(true), &json!("output")), "{answer}");
}

#[test]
fn a_pause_in_the_middle_of_a_chain_ends_the_wait() {
    let sea = Session::new();
    let mut mid = Session::new();
    mid.env.push(listening_ssh(&mid, &[("sea", &sea)]));
    mid.json(&["machine", "add", "sea"]);
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("mid", &mid)]));
    s.json(&["machine", "add", "mid"]);
    // The same number on both: one goes on, the other is done.
    assert_eq!((run(&sea, &["cat"]), run(&mid, &["true"])), ("t1".into(), "t1".into()));
    let mut c = framed::Framed::open(&s);
    let wait = json!({"id": "waits", "method": "terminal.wait", "params": {"terminal": "mid/sea/t1", "timeout": 100}});
    c.send(0, apollo_core::wire::DATA, wait.to_string().as_bytes());
    wait_until("the wait is there", || passed(&mid, "terminal.wait") == 1);
    mid.json(&["machine", "disconnect", "sea"]);
    let (_, _, answer) = c.read(std::time::Duration::from_secs(10)).expect("an answer");
    let answer: serde_json::Value = serde_json::from_slice(&answer).unwrap();
    assert_eq!(answer["error"]["data"]["kind"], "unavailable", "not another terminal's end: {answer}");
}

#[test]
fn events_shows_what_came_with_the_snapshot() {
    use std::io::{BufRead, Write};
    let s = Session::new();
    std::fs::create_dir_all(s.socket().parent().unwrap()).unwrap();
    let core = std::os::unix::net::UnixListener::bind(s.socket()).unwrap();
    let answers = std::thread::spawn(move || {
        let (mut stream, _) = core.accept().unwrap();
        std::io::BufReader::new(stream.try_clone().unwrap()).read_line(&mut String::new()).unwrap();
        let snapshot = json!({"jsonrpc": "2.0", "id": 1, "result": {"seq": 1, "terminals": [], "machines": []}});
        let event = json!({"jsonrpc": "2.0", "method": "event", "params": {"seq": 2, "type": "machine"}});
        stream.write_all(format!("{snapshot}\n{event}\n").as_bytes()).unwrap();
    });
    let out = s.apc(&["--json", "events", "--machines"]);
    answers.join().unwrap();
    std::fs::remove_file(s.socket()).unwrap();
    let out = String::from_utf8(out.stdout).unwrap();
    assert_eq!(out.lines().count(), 2, "{out}");
}

#[test]
fn a_machine_gets_a_new_address_in_one_step() {
    let (rohan, gondor, shire, mut s) = (Session::new(), Session::new(), Session::new(), Session::new());
    s.env.push(fake_ssh(&s, &[("rohan", &rohan), ("edoras", &rohan), ("gondor", &gondor), ("shire", &shire)]));
    s.json(&["machine", "add", "gondor"]);
    s.json(&["machine", "add", "rohan", "--name", "box"]);
    s.json(&["machine", "add", "shire", "--name", "last"]);
    let list = || {
        let machines = s.json(&["machine", "ls"])["machines"].clone();
        let of = |m: &serde_json::Value| format!("{} {}", m["name"].as_str().unwrap(), m["target"].as_str().unwrap());
        machines.as_array().unwrap().iter().map(of).collect::<Vec<_>>()
    };
    let before = ["gondor gondor", "box rohan", "last shire"];
    assert_eq!(list(), before);
    let t = run(&s, &["--on", "box", "cat"]);

    for (args, kind) in [
        (["nowhere", "--replace", "box"], "unreachable"),
        (["gondor", "--replace", "box"], "already_added"),
        (["edoras", "--replace", "mordor"], "machine_unknown"),
    ] {
        let (_, error) = s.err(&[&["--json", "machine", "add"], &args[..]].concat());
        assert_eq!(error["error"]["kind"], kind, "{error}");
        assert_eq!(list(), before);
        assert_eq!(s.json(&["get", &t])["state"], "live", "its line stays");
    }

    let added = s.json(&["machine", "add", "edoras", "--replace", "box"]);
    assert_eq!(added["id"], rohan.json(&["server", "status"])["core"]["id"]);
    s.json(&["machine", "add", "rohan", "--replace", "box", "--name", "crate"]);
    let after = ["gondor gondor", "crate rohan", "last shire"];
    assert_eq!(list(), after);
    let there = t.replace("box/", "crate/");
    wait_until("the line to its new address", || s.json(&["ls"]).to_string().contains(&there));
    s.apc(&["server", "stop"]);
    assert_eq!(list(), after, "also on disk");
}
