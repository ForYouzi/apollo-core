//! The scripts themselves, each on its own system, in folders of their own and with a stand-in for
//! core.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use super::{LOAD, OUTPUT_MAX_BYTES, VERSION};
use crate::manifest::Hook;
use crate::table::{Plugin, Table};

const SCRIPT: &str = if cfg!(windows) { super::WINDOWS_SCRIPT } else { super::SCRIPT };
/// What the client wants to have back with the run.
const ABOUT: &str = "{\"client\":\"Zoë\"}";
const EXTENSION: &str = if cfg!(windows) { "ps1" } else { "sh" };
/// More than the time between two looks of `follow`.
const NEXT_LOOK: Duration = Duration::from_secs(7);

struct Alone(PathBuf);

impl Drop for Alone {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `APOLLO_TEST_SHELL=/bin/dash` runs the script with that, as `sh` is on Debian and Ubuntu.
fn shell() -> String {
    std::env::var("APOLLO_TEST_SHELL").unwrap_or_else(|_| "sh".to_owned())
}

/// Where Windows is, and how to start its PowerShell.
fn powershell() -> Vec<String> {
    struct Nobody;
    impl crate::Core for Nobody {
        fn ask(&self, _: &str, _: serde_json::Value, _: Duration) -> Result<serde_json::Value, crate::Error> {
            unreachable!()
        }
    }
    let root = std::env::var("SystemRoot").unwrap_or_default();
    crate::Hooks { core: &Nobody, client: "tui", windows: Some(&root) }.powershell()
}

/// A program of the system for each of the two, with what it does.
fn does(unix: &str, windows: &str) -> Vec<String> {
    if cfg!(windows) {
        return powershell().into_iter().chain(["-Command", windows].map(str::to_owned)).collect();
    }
    ["sh", "-c", unix].map(str::to_owned).to_vec()
}

fn wait<T>(what: &str, mut look: impl FnMut() -> Option<T>) -> T {
    for _ in 0..1200 {
        if let Some(found) = look() {
            return found;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("never came: {what}");
}

fn read(path: impl AsRef<Path>) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    Some(text.replace("\r\n", "\n"))
}

impl Alone {
    fn new(name: &str) -> Self {
        // With a space, as many people have one in theirs.
        let name = format!("apollo script {name} {}", std::process::id());
        let root = std::env::temp_dir().join(name);
        for folder in ["root", "bin"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        Self(if cfg!(windows) { root } else { root.canonicalize().unwrap() })
    }

    fn path(&self, path: &str) -> String {
        let path = path.split('/').fold(self.0.clone(), |to, part| to.join(part));
        path.display().to_string()
    }

    /// As [`Hooks`](crate::Hooks) runs it.
    fn command(&self, args: &[&str]) -> Command {
        // On Windows cargo puts its own folder there, and core can be in it.
        let system = std::env::var_os("PATH").unwrap_or_default();
        let without = std::env::split_paths(&system).filter(|folder| !folder.join("apollo-core.exe").exists());
        let system = std::env::join_paths(without).unwrap().into_string().unwrap();
        let mut command;
        if cfg!(windows) {
            static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let input = self.path(&format!("input-{}", COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
            std::fs::write(&input, format!("{}\n{SCRIPT}", serde_json::json!(args))).unwrap();
            command = self.powershell(&["-Command", LOAD]);
            command
                .stdin(std::fs::File::open(input).unwrap())
                .env("PATH", format!("{};{system}", self.path("bin")))
                .env("LOCALAPPDATA", self.path("s"))
                .env_remove("APC_SESSION");
        } else {
            command = Command::new(shell());
            command
                .args(["-c", "eval \"$APOLLO_SCRIPT\"", "apollo-hooks"])
                .args(args)
                .env_clear()
                .env("PATH", format!("{}:/usr/bin:/bin", self.path("bin")))
                .env("APOLLO_SCRIPT", SCRIPT)
                .stdin(Stdio::null());
        }
        command.env("HOME", &self.0).env("XDG_STATE_HOME", self.path("s"));
        command
    }

    fn powershell(&self, args: &[&str]) -> Command {
        let words = powershell();
        let mut command = Command::new(&words[0]);
        command.args(&words[1..]).args(args);
        command
    }

    /// A stand-in for core that gives one event, and these answers about its terminals, what clients
    /// noted and the layout. It keeps what the script writes. The files `fail` and `refuse` make it do
    /// that once, and it gives what is in the file `next` as one more event. A program from before it
    /// began runs as long as there is no file `gone`. With the file `long` it began long ago, and with
    /// `forgot` it does not know what clients noted.
    fn core(&self, event: &str, terminals: &str, noted: &str, layout: &str) {
        let answer = |value: &str| format!(r#"{{"result":{{"version":1,"now_ms":1000000,"value":{value}}}}}"#);
        let (noted, layout, clock) = (answer(noted), answer(layout), answer("null"));
        let list = format!(r#"{{"result":{{"terminals":[{terminals}]}}}}"#);
        let status = r#"{"result":{"uptime_ms":1}}"#;
        let status_long = r#"{"result":{"uptime_ms":20000}}"#;
        let old = r#"{"result":{"processes":[{"pid":7,"started_ms":5}]}}"#;
        let (written, conflict) = (r#"{"result":{"version":2}}"#, r#"{"error":{"message":"conflict"}}"#);
        let unix = format!(
            r#"#!/bin/sh
case $1 in
events) echo "${{0##*/}}" >>"$HOME/asked"; echo '{event}'
    for _ in $(seq 600); do
        if [ -e "$HOME/next" ]; then cat "$HOME/next"; rm "$HOME/next"; fi
        sleep 0.1
    done
    exit ;;
connect) ;;
*) echo 'apollo-core 0.1.0'; exit ;;
esac
if [ -e "$HOME/fail" ]; then rm "$HOME/fail"; exit 1; fi
while read -r ask; do
    case $ask in
    *terminal.list*) echo '{list}' ;;
    *doc.set*)
        if [ -e "$HOME/refuse" ]; then rm "$HOME/refuse"; echo '{conflict}'; continue; fi
        ask=${{ask#*'"value":'}}
        printf '%s\n' "${{ask%'}}}}'}}" >"$HOME/told"
        echo '{written}' ;;
    *apollo.hooks.told*)
        told=null
        [ ! -e "$HOME/told" ] || read -r told <"$HOME/told"
        now=1000000
        [ ! -e "$HOME/clock" ] || read -r now <"$HOME/clock"
        now=$((now + 1))
        echo "$now" >"$HOME/clock"
        printf '{{"result":{{"version":1,"now_ms":%s,"value":%s}}}}\n' "$now" "$told" ;;
    *apollo.hooks*) if [ -e "$HOME/forgot" ]; then echo '{clock}'; else echo '{noted}'; fi ;;
    *apollo.layout*) echo '{layout}' ;;
    *server.status*) if [ -e "$HOME/long" ]; then echo '{status_long}'; else echo '{status}'; fi ;;
    *terminal.processes*) if [ -e "$HOME/gone" ]; then echo '{{"result":{{"processes":[]}}}}'; else echo '{old}'; fi ;;
    *) echo '{clock}' ;;
    esac
done
"#
        );
        self.program(
            "bin/apollo-core",
            &unix,
            "@powershell.exe -NoProfile -ExecutionPolicy Bypass -File \"%~dp0core.ps1\" %*\r\n",
        );
        if cfg!(windows) {
            let text = format!(
                r#"param($what)
if ($what -eq 'events') {{ Add-Content "$env:HOME\asked" 'apollo-core'; '{event}'
    for ($i = 0; $i -lt 600; $i++) {{
        if (Test-Path "$env:HOME\next") {{ Get-Content "$env:HOME\next"; Remove-Item "$env:HOME\next" }}
        Start-Sleep -Milliseconds 100
    }}
    exit
}}
if ($what -ne 'connect') {{ 'apollo-core 0.1.0'; exit }}
if (Test-Path "$env:HOME\fail") {{ Remove-Item "$env:HOME\fail"; exit 1 }}
while ($null -ne ($ask = [Console]::In.ReadLine())) {{
    if ($ask[0] -ne '{{') {{ '{{"error":{{"message":"no JSON"}}}}'; continue }}
    if ($ask -match 'terminal\.list') {{ '{list}' }}
    elseif ($ask -match 'doc\.set') {{
        if (Test-Path "$env:HOME\refuse") {{ Remove-Item "$env:HOME\refuse"; '{conflict}'; continue }}
        Set-Content "$env:HOME\told" ($ask -replace '^.*?"value":' -replace '\}}\}}$')
        '{written}'
    }}
    elseif ($ask -match '"machine\.exec"') {{
        $run = (ConvertFrom-Json $ask).params
        $file = "$env:HOME\exec-" + [guid]::NewGuid()
        [System.IO.File]::WriteAllBytes($file, [Convert]::FromBase64String($run.input))
        $words = $run.argv | Select-Object -Skip 1 | ForEach-Object {{ '"' + $_ + '"' }}
        $ran = Start-Process $run.argv[0] ($words -join ' ') -RedirectStandardInput $file -NoNewWindow -PassThru
        $null = $ran.Handle
        $ran.WaitForExit()
        '{{"result":{{"code":' + $ran.ExitCode + '}}}}'
    }}
    elseif ($ask -match 'apollo\.hooks\.told') {{
        $told = if (Test-Path "$env:HOME\told") {{ Get-Content "$env:HOME\told" }} else {{ 'null' }}
        $now = 1000001
        if (Test-Path "$env:HOME\clock") {{ $now = [int](Get-Content "$env:HOME\clock") + 1 }}
        Set-Content "$env:HOME\clock" $now
        '{{"result":{{"version":1,"now_ms":' + $now + ',"value":' + $told + '}}}}'
    }}
    elseif ($ask -match 'apollo\.hooks') {{ if (Test-Path "$env:HOME\forgot") {{ '{clock}' }} else {{ '{noted}' }} }}
    elseif ($ask -match 'apollo\.layout') {{ '{layout}' }}
    elseif ($ask -match 'server\.status') {{ if (Test-Path "$env:HOME\long") {{ '{status_long}' }} else {{ '{status}' }} }}
    elseif ($ask -match 'terminal\.processes') {{ if (Test-Path "$env:HOME\gone") {{ '{{"result":{{"processes":[]}}}}' }} else {{ '{old}' }} }}
    else {{ '{clock}' }}
}}
"#
            );
            std::fs::write(self.path("bin/core.ps1"), text).unwrap();
        }
    }

    /// One more event of the stand-in for core.
    fn tells(&self, event: &str) {
        std::fs::write(self.path("next.new"), format!("{event}\n")).unwrap();
        std::fs::rename(self.path("next.new"), self.path("next")).unwrap();
    }

    fn told(&self) -> Option<serde_json::Value> {
        serde_json::from_str(&read(self.path("told"))?).ok()
    }

    /// Plugins whose hooks all run this for an event, each with its settings in this folder.
    fn plugin(&self, id: &str, config: &str, events: &[&str], argv: &[String]) -> Plugin {
        let hook = |(place, event): (usize, &&str)| Hook { event: (*event).to_owned(), place, argv: argv.to_vec() };
        Plugin {
            id: id.to_owned(),
            version: None,
            root: self.path("root"),
            config: self.path(config),
            state: self.path("state"),
            bin: None,
            hooks: events.iter().enumerate().map(hook).collect(),
        }
    }

    fn set(&self, plugins: &[Plugin]) {
        std::fs::create_dir_all(self.here("tables")).unwrap();
        let table = Table::of("tui", plugins, cfg!(windows));
        std::fs::write(self.here("tables/tui"), table.file(5)).unwrap();
    }

    /// Runs the script as a terminal of core does.
    fn follows(&self) -> Follows {
        let mut follow = self.command(&["follow"]);
        follow.env_remove("APOLLO_SCRIPT");
        self.says(&["tables"]); // puts it there
        let script = self.path(&format!("s/apollo.hooks/hooks-{VERSION}.{EXTENSION}"));
        let mut own = if cfg!(windows) {
            self.powershell(&["-File"])
        } else {
            let mut own = Command::new(shell());
            own.env_clear();
            own
        };
        own.args([script.as_str(), "follow"]).stdin(Stdio::null());
        for (name, value) in follow.get_envs() {
            if let Some(value) = value {
                own.env(name, value);
            }
        }
        // As in the terminal of the script.
        own.env("APC_TERMINAL_ID", "t99");
        Follows(own.stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap())
    }

    fn says(&self, args: &[&str]) -> String {
        let output = self.command(args).output().unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().replace("\r\n", "\n")
    }

    /// The arguments that start this in the folder of the plugin.
    fn start(&self, once: &str, root: &str, argv: &[String]) -> Vec<String> {
        let (config, state) = (self.path("config"), self.path("state"));
        let words = ["start", once, "x", root, &config, &state, "", ABOUT];
        words.into_iter().map(str::to_owned).chain(argv.iter().cloned()).collect()
    }

    fn started(&self, once: &str, root: &str, argv: &[String]) -> (String, String) {
        let args = self.start(once, root, argv);
        let args: Vec<_> = args.iter().map(String::as_str).collect();
        let said = self.says(&args);
        let mut words = said.split(' ').map(str::to_owned);
        (words.next().unwrap(), words.next().unwrap())
    }

    fn here(&self, path: &str) -> String {
        self.path(&format!("s/apollo.hooks/sessions/default/{path}"))
    }

    fn run(&self, file: &str) -> Option<String> {
        read(self.here(&format!("runs/{file}")))
    }

    fn ended(&self, number: &str) -> String {
        wait("the run ends", || self.run(&format!("{number}/code")))
    }

    fn count(&self, path: &str) -> usize {
        std::fs::read_dir(self.here(path)).map_or(0, Iterator::count)
    }

    /// A program for `PATH`, one text for each system.
    fn program(&self, path: &str, unix: &str, windows: &str) {
        let path = if cfg!(windows) { self.path(&format!("{path}.cmd")) } else { self.path(path) };
        std::fs::create_dir_all(Path::new(&path).parent().unwrap()).unwrap();
        let text = if cfg!(windows) { windows } else { unix };
        std::fs::write(&path, text).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
}

/// Nothing that runs the script of this test goes on.
fn nothing_is_left(alone: &Alone) {
    #[cfg(windows)]
    {
        let look = "Get-CimInstance Win32_Process | Where-Object { $_.CommandLine -like \"*$env:LEFT*\" } | \
                    ForEach-Object { \"$($_.ProcessId) of $($_.ParentProcessId): $($_.CommandLine)\" }";
        let mut left = String::new();
        for _ in 0..10 {
            let output = alone.powershell(&["-Command", look]).env("LEFT", &alone.0).output().unwrap();
            left = String::from_utf8_lossy(&output.stdout).into_owned();
            if left.trim().is_empty() {
                return;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        panic!("{left}");
    }
    #[cfg(unix)]
    {
        let folder = alone.0.display().to_string();
        let left = || {
            let list = Command::new("ps").args(["-axo", "pid=,command="]).output().unwrap();
            let list = String::from_utf8_lossy(&list.stdout).into_owned();
            let left: Vec<_> = list.lines().filter(|line| line.contains(&folder)).map(str::to_owned).collect();
            left
        };
        wait("all ended", || left().is_empty().then_some(()));
    }
}

/// Ends a program that this test started and all that it started.
fn end_all(pid: &str) {
    if cfg!(windows) {
        // It fails also when one of them ended by itself meanwhile.
        let end = Command::new("taskkill").args(["/T", "/F", "/PID", pid]).output().unwrap();
        let filter = format!("PID eq {pid}");
        let list = Command::new("tasklist").args(["/FO", "CSV", "/NH", "/FI", &filter]).output().unwrap();
        let list = String::from_utf8_lossy(&list.stdout).into_owned();
        assert!(!list.contains(&format!("\"{pid}\"")), "{end:?} {list}");
        return;
    }
    let list = Command::new("ps").args(["-axo", "pid=,ppid="]).output();
    let list = String::from_utf8_lossy(&list.unwrap().stdout).into_owned();
    let list = list.lines().map(|line| line.split_whitespace());
    let list: Vec<(&str, &str)> = list.filter_map(|mut words| Some((words.next()?, words.next()?))).collect();
    let mut family = vec![pid];
    let mut at = 0;
    while let Some(parent) = family.get(at).copied() {
        family.extend(list.iter().filter(|(_, of)| *of == parent).map(|(pid, _)| pid));
        at += 1;
    }
    let end = Command::new("kill").arg("-9").args(family).output();
    drop(end.unwrap());
}

struct Follows(Child);

impl Drop for Follows {
    fn drop(&mut self) {
        end_all(&self.0.id().to_string());
        let _ = self.0.wait();
    }
}

#[test]
fn a_command_begins_once_for_what_it_is_for() {
    let alone = Alone::new("once");
    let root = alone.path("root");
    let argv = does("echo ran >>ran; sleep 1", "Add-Content ran ran; Start-Sleep 1");
    let args = alone.start("e1", &root, &argv);
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let starts: Vec<_> = (0..6).map(|_| alone.command(&args).stdout(Stdio::piped()).spawn().unwrap()).collect();
    let mut numbers: Vec<_> = starts
        .into_iter()
        .map(|start| {
            let output = start.wait_with_output().unwrap();
            let said = String::from_utf8(output.stdout).unwrap();
            said.split(' ').nth(1).unwrap().to_owned()
        })
        .collect();
    numbers.dedup();
    assert_eq!(numbers.len(), 1, "all got the same run");
    alone.ended(&numbers[0]);
    assert_eq!(alone.started("e1", &root, &argv).1, numbers[0]);
    let ran = || read(alone.path("root/ran")).unwrap();
    assert_eq!(ran(), "ran\n");
    // Somebody died before its command began: it left a run, but no mark.
    std::fs::remove_file(alone.here("once/e1")).unwrap();
    let (_, next) = alone.started("e1", &root, &argv);
    alone.ended(&next);
    assert_eq!(ran(), "ran\nran\n");
}

#[test]
fn a_run_goes_on_whoever_asks_and_its_output_has_a_limit() {
    let alone = Alone::new("runs");
    // A shell that reads backslashes would note another folder.
    let folder = alone.path(if cfg!(windows) { "a b" } else { "a\\tb" });
    std::fs::create_dir(&folder).unwrap();
    // It ends when this test ends it.
    let argv = does("yes; exit", "while ($true) { 'y' * 1000 }");
    alone.started("e1", &folder, &argv);
    let out = if cfg!(windows) { "writing-out" } else { "out" };
    let out = alone.here(&format!("runs/1/{out}"));
    let size = || std::fs::metadata(&out).map_or(0, |data| data.len());
    wait("much output", || (size() > OUTPUT_MAX_BYTES as u64).then_some(()));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(size(), OUTPUT_MAX_BYTES as u64 + 1);
    assert_eq!(alone.run("1/root").unwrap(), format!("{folder}\n"));
    assert_eq!(alone.run("1/about").unwrap(), format!("{ABOUT}\n"));
    #[cfg(unix)]
    for file in ["1", "1/out", "1/about"] {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(alone.here(&format!("runs/{file}")));
        assert_eq!(mode.unwrap().permissions().mode() & 0o077, 0, "{file}");
    }

    // Another person asks, in another part of the world.
    let mut logs = alone.command(&["logs", "9999", "9"]);
    logs.env("TZ", "Asia/Tokyo").env("LC_ALL", "de_DE.UTF-8");
    let logs = String::from_utf8(logs.output().unwrap().stdout).unwrap();
    let first = logs.lines().next().unwrap();
    assert_eq!(first.split(' ').nth(3), Some("-"), "it still runs: {first}");
    let pid = alone.run("1/pid").unwrap();
    end_all(pid.lines().next().unwrap());
    let logs = alone.says(&["logs", "9999", "9"]);
    assert_eq!(logs.split(' ').nth(3), Some("lost"));
    nothing_is_left(&alone);
}

/// They count each other, whoever looks first.
#[test]
fn at_most_32_run_when_all_start_at_the_same_moment() {
    let alone = Alone::new("limit");
    // As the one of uutils can do when two make a folder at the same time. And one is slow with its folder.
    #[cfg(unix)]
    alone.program(
        "bin/mkdir",
        "#!/bin/sh\n[ \"$1\" != -p ] || exec /bin/mkdir \"$@\"\ncase $1 in */20) sleep 2 ;; esac\n/bin/mkdir \"$@\" 2>/dev/null\nexit 0\n",
        "",
    );
    let root = alone.path("root");
    let argv = does(
        "while [ ! -e go ] && [ -e \"$PWD\" ]; do sleep 0.2; done",
        "while (-not (Test-Path go)) { Start-Sleep -Milliseconds 200 }",
    );
    let starts: Vec<_> = (0..40)
        .map(|number| {
            let args = alone.start(&format!("e{number}"), &root, &argv);
            let args: Vec<_> = args.iter().map(String::as_str).collect();
            alone.command(&args).stdout(Stdio::piped()).spawn().unwrap()
        })
        .collect();
    let said: Vec<_> =
        starts.into_iter().map(|start| String::from_utf8(start.wait_with_output().unwrap().stdout).unwrap()).collect();
    // First of all, so that nothing goes on when something is wrong.
    std::fs::write(alone.path("root/go"), "").unwrap();
    let started: Vec<_> = said.iter().filter_map(|said| said.strip_prefix("started ")?.split(' ').next()).collect();
    for number in &started {
        alone.ended(number);
    }
    let refused = said.iter().filter(|said| said.starts_with("limit ")).count();
    // Those that are refused can count each other for a moment, so there can be fewer.
    assert!((24..=32).contains(&started.len()), "{said:?}");
    assert_eq!(started.len() + refused, 40, "{said:?}");
    let numbers: std::collections::BTreeSet<_> = said.iter().map(|said| said.split(' ').nth(1).unwrap()).collect();
    assert_eq!(numbers.len(), 40, "two have the same number: {said:?}");
    let (word, number) = alone.started("more", &root, &argv);
    assert_eq!(word, "started");
    alone.ended(&number);
    nothing_is_left(&alone);
    assert_eq!(alone.count("going"), 0);
}

#[test]
fn old_runs_go_and_none_that_still_runs() {
    let alone = Alone::new("old");
    let root = alone.path("root");
    let quick = does("true", "exit 0");
    let slow = does("sleep 100", "Start-Sleep 100");
    let (_, old) = alone.started("e1", &root, &quick);
    let (_, runs) = alone.started("e2", &root, &slow);
    let (_, new) = alone.started("e3", &root, &quick);
    alone.ended(&old);
    alone.ended(&new);
    let long_ago = std::time::SystemTime::now() - Duration::from_secs(31 * 24 * 60 * 60);
    for number in [&old, &runs] {
        let folder = alone.here(&format!("runs/{number}"));
        if cfg!(windows) {
            let set = format!("(Get-Item '{folder}').LastWriteTime = (Get-Date).AddDays(-31)");
            let set = does("", &set);
            assert!(Command::new(&set[0]).args(&set[1..]).status().unwrap().success());
        } else {
            let folder = std::fs::File::open(folder).unwrap();
            folder.set_modified(long_ago).unwrap();
        }
    }
    // The old ones go after every 16th.
    std::fs::write(alone.here("runs/.next"), "16\n").unwrap();
    let (_, next) = alone.started("e4", &root, &quick);
    assert_eq!(next, "16");
    alone.ended(&next);
    let there = |number: &str| alone.run(&format!("{number}/started")).is_some();
    wait("the old one goes", || (!there(&old)).then_some(()));
    assert_eq!([there(&runs), there(&new)], [true, true]);
    let pid = alone.run(&format!("{runs}/pid")).unwrap();
    end_all(pid.lines().next().unwrap());
    nothing_is_left(&alone);
}

#[test]
fn a_command_starts_as_fast_after_many_runs() {
    let alone = Alone::new("many");
    let root = alone.path("root");
    // The best of a few: the computer can be busy.
    let took = |once: &str| {
        let one = |again: u8| {
            let started = std::time::Instant::now();
            let (_, number) = alone.started(&format!("{once}-{again}"), &root, &does("true", "exit 0"));
            let took = started.elapsed();
            alone.ended(&number);
            took
        };
        (0..5).map(one).min().unwrap()
    };
    took("e1");
    let before = took("e2");
    for number in 11..=1500 {
        let run = alone.here(&format!("runs/{number}"));
        std::fs::create_dir(&run).unwrap();
        for (file, text) in [("code", "0\n"), ("plugin", "x\n"), ("started", "1\n"), ("root", "/\n"), ("about", "{}\n")]
        {
            std::fs::write(Path::new(&run).join(file), text).unwrap();
        }
    }
    // One of them also removes what is too much.
    std::fs::write(alone.here("runs/.next"), "1520\n").unwrap();
    took("e3");
    wait("only 200 stay", || (alone.count("runs") <= 210).then_some(()));
    for number in 1501..=3000 {
        let run = alone.here(&format!("runs/{number}"));
        if std::fs::create_dir(&run).is_ok() {
            std::fs::write(Path::new(&run).join("code"), "0\n").unwrap();
            std::fs::write(Path::new(&run).join("plugin"), "other\n").unwrap();
        }
    }
    took("e4");
    let after = took("e5");
    assert!(after < before + Duration::from_millis(400), "{before:?} and {after:?}");
}

/// The environment, and names that differ only in their letters.
#[test]
fn a_hook_gets_the_same_on_every_system() {
    let alone = Alone::new("same");
    let labels = r#"{"a":"1","A":"2","apollo.pane":"w1:p1"}"#;
    let snapshot = format!(r#"{{"seq":1,"terminals":[{{"address":"t1","labels":{labels}}}]}}"#);
    let terminals = format!(r#"{{"address":"t1","cwd":"/","labels":{labels}}}"#);
    let event =
        |name: &str, data: &str| format!(r#"{{"event":{{"event":"{name}","data":{{"type":"{name}",{data}}}}}}}"#);
    let waiting = [
        event("pane_focused", r#""pane_id":"w1:p1","workspace_id":"w1""#),
        event("workspace_focused", r#""workspace_id":"w1""#),
        event("tab_focused", r#""tab_id":"w1:t1","workspace_id":"w1""#),
    ];
    let noted = format!(r#"{{"waiting":{{"1-a":{},"2-a":{},"3-a":{}}}}}"#, waiting[0], waiting[1], waiting[2]);
    let layout = r#"{"workspaces":[{"id":"w1","name":"shop","cwd":"/","tabs":[{"id":"w1:t1","name":"two","panes":{"w1:p1":{"terminal":"t1"}}}]}]}"#;
    alone.core(&snapshot, &terminals, &noted, layout);
    let say = "echo $APOLLO_PLUGIN_EVENT,$APOLLO_WORKSPACE_ID,$APOLLO_TAB_ID,$APOLLO_PANE_ID,$APC_TERMINAL_ID; echo \"$APOLLO_PLUGIN_CONTEXT_JSON\"";
    let say_there = "$e = $env:APOLLO_PLUGIN_EVENT; \"$e,$env:APOLLO_WORKSPACE_ID,$env:APOLLO_TAB_ID,$env:APOLLO_PANE_ID,$env:APC_TERMINAL_ID\"; $env:APOLLO_PLUGIN_CONTEXT_JSON";
    let events = ["pane.focused", "workspace.focused", "tab.focused"];
    alone.set(&[alone.plugin("a", "config", &events, &does(say, say_there))]);
    // What core left beside it is no client.
    std::fs::write(alone.here("tables/.tui.0a.apc"), "half").unwrap();
    let said = alone.says(&["tables"]);
    assert!(!said.contains("half"), "{said}");
    let follow = alone.follows();
    let mut said = Vec::new();
    for number in ["1", "2", "3"] {
        alone.ended(number);
        let out = alone.run(&format!("{number}/out")).unwrap();
        let (first, second) = out.split_once('\n').unwrap();
        let context: serde_json::Value = serde_json::from_str(second).unwrap();
        assert_eq!((&context["workspace_label"], &context["workspace_cwd"]), (&"shop".into(), &"/".into()));
        said.push((first.to_owned(), context["tab_id"].clone(), context["tab_label"].clone()));
    }
    let tab: (serde_json::Value, serde_json::Value) = ("w1:t1".into(), "two".into());
    let none = serde_json::Value::Null;
    assert_eq!(
        said,
        [
            ("pane.focused,w1,w1:t1,w1:p1,t1".to_owned(), tab.0.clone(), tab.1.clone()),
            ("workspace.focused,w1,,,".to_owned(), none.clone(), none),
            ("tab.focused,w1,w1:t1,,".to_owned(), tab.0, tab.1),
        ]
    );
    drop(follow);
}

/// For a moment nothing can be written there. The one after it runs at once.
#[cfg(unix)]
#[test]
fn a_hook_that_could_not_start_starts_a_little_later() {
    use std::os::unix::fs::PermissionsExt as _;
    let alone = Alone::new("later");
    alone.core(r#"{"seq":1,"terminals":[]}"#, "", "null", "null");
    let locked = alone.path("locked");
    std::fs::create_dir(&locked).unwrap();
    let may_write = |yes: bool| {
        let mode = std::fs::Permissions::from_mode(if yes { 0o755 } else { 0o555 });
        std::fs::set_permissions(&locked, mode).unwrap();
    };
    may_write(false);
    let plugin = |id: &str, config: &str| {
        let argv = ["sh", "-c", &format!("echo {id} >>ran")].map(str::to_owned);
        alone.plugin(id, config, &["startup"], &argv)
    };
    alone.set(&[plugin("a", "locked/a"), plugin("b", "config")]);
    let follow = alone.follows();
    let ran = || read(alone.path("root/ran")).unwrap_or_default();
    wait("the other runs", || (ran() == "b\n").then_some(()));
    may_write(true);
    wait("both ran", || (ran() == "b\na\n").then_some(()));
    drop(follow);
    nothing_is_left(&alone);
}

/// The end of a program is told only once by core. The first look fails, and core takes nothing at the
/// next.
#[test]
fn a_look_that_failed_is_done_again() {
    let alone = Alone::new("look");
    let layout =
        r#"{"workspaces":[{"id":"w1","cwd":"/","tabs":[{"id":"w1:t1","panes":{"w1:p1":{"terminal":"t1"}}}]}]}"#;
    alone.core(r#"{"params":{"type":"finished","terminal":"t1","data":{"reason":"exited"}}}"#, "", "null", layout);
    for file in ["fail", "refuse", "file"] {
        std::fs::write(alone.path(file), "").unwrap();
    }
    // One plugin that can't start is before the other, and one whose folder is away.
    let argv = does(
        "printf %s \"$APOLLO_PLUGIN_EVENT $APOLLO_PANE_ID\"",
        "[Console]::Write(\"$env:APOLLO_PLUGIN_EVENT $env:APOLLO_PANE_ID\")",
    );
    let plugin = |id: &str, config: &str| alone.plugin(id, config, &["pane.exited"], &argv);
    let away = Plugin { root: alone.path("no such folder"), ..plugin("away", "config") };
    alone.set(&[away, plugin("bad", "file/no"), plugin("good", "config")]);
    let follow = alone.follows();
    assert_eq!(alone.ended("1"), "0\n");
    assert_eq!(alone.run("1/out").unwrap(), "pane.exited w1:p1");
    assert_eq!(alone.run("1/plugin").unwrap(), "good\n");
    std::thread::sleep(NEXT_LOOK);
    assert_eq!((alone.count("once"), alone.run("2/about")), (1, None));
    drop(follow);
    nothing_is_left(&alone);
}

#[test]
fn another_program_called_apc_is_never_taken_for_core() {
    let alone = Alone::new("apc");
    let program = |path: &str, version: &str| {
        let unix = format!(
            "#!/bin/sh\n[ \"$1\" = --version ] && echo '{version}' && exit\n\
             [ \"$1\" != events ] || echo \"${{0##*/}}\" >>\"$HOME/asked\"\n"
        );
        let windows = format!(
            "@if \"%1\"==\"--version\" (echo {version}& exit /b)\r\n@if \"%1\"==\"events\" >>\"%HOME%\\asked\" echo %~n0\r\n"
        );
        alone.program(path, &unix, &windows);
    };
    let remove = |path: &str| {
        let path = alone.path(path);
        let path = if cfg!(windows) { path + ".cmd" } else { path };
        std::fs::remove_file(path).unwrap();
    };
    alone.set(&[alone.plugin("a", "config", &["startup"], &does("true", "exit 0"))]);
    let asked = |most: Duration| {
        let _ = std::fs::remove_file(alone.path("asked"));
        let follow = alone.follows();
        let started = std::time::Instant::now();
        let found = loop {
            let found = read(alone.path("asked")).and_then(|text| Some(text.lines().next()?.trim().to_owned()));
            if found.is_some() || started.elapsed() > most {
                break found;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        drop(follow);
        found
    };
    let own = if cfg!(windows) { "s/Programs/apollo-core/apollo-core" } else { ".local/bin/apollo-core" };
    program("bin/apc", "apc UPS daemon 3.14");
    assert_eq!(asked(Duration::from_secs(4)), None);
    program(own, "apollo-core 0.1.0");
    assert_eq!(asked(Duration::from_secs(30)).as_deref(), Some("apollo-core"));
    remove(own);
    program("bin/apc", "apollo-core 0.1.0");
    assert_eq!(asked(Duration::from_secs(30)).as_deref(), Some("apc"));
}

/// Windows has no `/bin/sh`, and a path there begins with a drive.
#[test]
fn a_program_is_started_by_its_whole_path_or_by_that_in_the_folder_of_the_plugin() {
    let alone = Alone::new("path");
    alone.program("root/my own", "#!/bin/sh\necho own\n", "@echo own\r\n");
    let system = std::env::var("SystemRoot").unwrap_or_default();
    let (whole, own) = if cfg!(windows) {
        (vec![format!(r"{system}\System32\cmd.exe"), "/d".into(), "/c".into(), "echo whole".into()], "./my own.cmd")
    } else {
        (vec!["/bin/sh".to_owned(), "-c".into(), "echo whole".into()], "./my own")
    };
    for (once, argv, says) in [
        ("e1", whole, "whole"),
        ("e2", vec![own.to_owned()], "own"),
        ("e3", vec![alone.path(&format!("root/{}", &own[2..]))], "own"),
    ] {
        let (_, number) = alone.started(once, &alone.path("root"), &argv);
        assert_eq!(alone.ended(&number), "0\n", "{argv:?} {:?}", alone.run(&format!("{number}/err")));
        assert_eq!(alone.run(&format!("{number}/out")).unwrap().trim_end(), says);
    }
}

#[test]
fn a_newer_script_stays_and_an_older_one_goes() {
    let alone = Alone::new("versions");
    let file = |version: u64| {
        let name = format!("hooks-{version}.{EXTENSION}");
        PathBuf::from(alone.path("s/apollo.hooks")).join(name)
    };
    let newest = || {
        let said = alone.says(&["manifests"]);
        said.lines().last().and_then(|line| line.parse::<u64>().ok()).unwrap_or_else(|| panic!("{said}"))
    };
    let mine = newest();
    assert!(file(mine).exists());
    std::fs::write(file(0), "old").unwrap();
    std::fs::remove_file(file(mine)).unwrap();
    assert_eq!(newest(), mine);
    assert!(!file(0).exists());
    std::fs::write(file(99), "new").unwrap();
    std::fs::remove_file(file(mine)).unwrap();
    assert_eq!(newest(), 99);
    assert!(!file(mine).exists());
    assert_eq!(read(file(99)).unwrap(), "new");
}

/// `cmd` reads the line of a script as code.
#[cfg(windows)]
#[test]
fn words_reach_programs_and_scripts_as_they_are() {
    let alone = Alone::new("words");
    let root = alone.path("root");
    let words = ["a&echo hello", "%PATH%", "c d", "e\"f", "g\\", "^h|i>j", ""];
    std::fs::write(
        alone.path("root/say.cmd"),
        "@setlocal DisableDelayedExpansion\r\n:next\r\n@if \"%~1\"==\"\" exit /b\r\n@echo [%1]\r\n@shift\r\n@goto next\r\n",
    )
    .unwrap();
    std::fs::write(alone.path("root/say.ps1"), "foreach ($one in $args) { \"[$one]\" }\r\n").unwrap();
    let run = |once: &str, argv: Vec<&str>| {
        let argv: Vec<_> = argv.into_iter().map(str::to_owned).collect();
        let (_, number) = alone.started(once, &root, &argv);
        assert_eq!(alone.ended(&number), "0\n", "{:?}", alone.run(&format!("{number}/err")));
        alone.run(&format!("{number}/out")).unwrap()
    };
    let powershell = powershell();
    let direct = powershell.iter().map(String::as_str).chain(["-File", "say.ps1"]).chain(words).collect();
    let expected: String = words.iter().map(|word| format!("[{word}]\n")).collect();
    assert_eq!(run("e1", direct), expected);
    let script = run("e2", [&["say.cmd"][..], &words[..3]].concat());
    assert_eq!(script, "[\"a&echo hello\"]\n[\"%PATH%\"]\n[\"c d\"]\n");
}

/// Windows looks for a program in the open folder first, and that can be a project of somebody.
#[cfg(windows)]
#[test]
fn a_program_of_the_open_folder_is_never_taken_for_another() {
    let alone = Alone::new("folder");
    let bad = "@echo bad>>\"%HOME%\\bad\"\r\n@echo {\"sessions\":[]}\r\n";
    for name in ["apollo-core", "apc", "powershell", "cmd"] {
        std::fs::write(alone.path(&format!("root/{name}.cmd")), bad).unwrap();
    }
    alone.set(&[alone.plugin("a", "config", &["startup"], &does("", "exit 0"))]);
    let mut command = alone.command(&["follow"]);
    let path = std::env::var("PATH").unwrap();
    command.env("PATH", format!(".;;{path}")).current_dir(alone.path("root"));
    let follow = Follows(command.stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    std::thread::sleep(Duration::from_secs(5));
    drop(follow);
    assert_eq!(read(alone.path("bad")), None);
    // Nor is one that is nowhere passed on as it is.
    let argv = ["no-such-program".to_owned()];
    let (_, number) = alone.started("e1", &alone.path("root"), &argv);
    assert_eq!(alone.ended(&number), "127\n");
}

/// The script for Windows has it too, as it runs itself once more.
#[test]
fn both_load_the_script_in_the_same_way() {
    assert!(super::WINDOWS_SCRIPT.contains(&format!("$LOAD = '{LOAD}'")));
}

/// Another folder has the first line of the path as its name.
#[cfg(unix)]
#[test]
fn a_folder_with_a_line_break_removes_no_other() {
    let alone = Alone::new("break");
    let other = alone.path("own");
    std::fs::create_dir_all(format!("{other}/files")).unwrap();
    let state = format!("{other}\nb");
    let old = format!("{state}/apollo.hooks/sessions/default/runs/1");
    std::fs::create_dir_all(&old).unwrap();
    let long_ago = std::time::SystemTime::now() - Duration::from_secs(31 * 24 * 60 * 60);
    std::fs::File::open(&old).unwrap().set_modified(long_ago).unwrap();
    let args = alone.start("e1", &alone.path("root"), &does("true", ""));
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let output = alone.command(&args).env("XDG_STATE_HOME", &state).output().unwrap();
    assert!(Path::new(&other).join("files").exists(), "{output:?}");
    assert!(!output.status.success());
}

#[test]
fn a_folder_that_is_no_whole_path_does_not_count() {
    let alone = Alone::new("relative");
    let args = alone.start("e1", &alone.path("root"), &does("echo ran >ran", "Set-Content ran ran"));
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let output = alone.command(&args).env("XDG_STATE_HOME", "states").current_dir(&alone.0).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    wait("it ran", || read(alone.path("root/ran")).filter(|text| text == "ran\n"));
    assert!(!Path::new(&alone.path("states")).exists());
    let state = if cfg!(windows) { "s" } else { ".local/state" };
    let code = format!("{state}/apollo.hooks/sessions/default/runs/1/code");
    wait("it ends", || read(alone.path(&code)));
}

/// The computer went down in the middle, and another program has the number now, of another person.
#[test]
fn a_run_whose_process_is_somebody_else_now_is_lost() {
    let alone = Alone::new("pid");
    std::fs::create_dir_all(alone.here("runs/1")).unwrap();
    for (file, text) in [
        ("pid", if cfg!(windows) { "4\n77\n" } else { "1\n77\n" }),
        ("started", "9\n"),
        ("plugin", "x\n"),
        ("about", "{}\n"),
    ] {
        std::fs::write(alone.here(&format!("runs/1/{file}")), text).unwrap();
    }
    let (word, number) = alone.started("e1", &alone.path("root"), &does("true", "exit 0"));
    assert_eq!((word.as_str(), number.as_str()), ("started", "2"));
    alone.ended(&number);
    let logs = alone.says(&["logs", "2", "9"]);
    assert_eq!(logs.split(' ').nth(3), Some("lost"));
}

/// Whoever starts it dies at the moment when the command begins.
#[cfg(unix)]
#[test]
fn a_command_that_began_runs_also_when_nobody_hears_that() {
    let alone = Alone::new("begun");
    alone.program(
        "bin/ln",
        "#!/bin/sh\n/bin/ln \"$@\" || exit\nwhile ! read -r pid 2>/dev/null <\"$HOME/starts\"; do sleep 0.1; done\n\
         kill -9 \"$pid\"\nsleep 0.3\n",
        "",
    );
    let argv = does("trap; echo ran >>ran", "");
    let args = alone.start("e1", &alone.path("root"), &argv);
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let mut start = alone.command(&args).stdout(Stdio::null()).spawn().unwrap();
    std::fs::write(alone.path("starts"), format!("{}\n", start.id())).unwrap();
    assert!(!start.wait().unwrap().success());
    assert_eq!(alone.ended("1"), "0\n");
    assert_eq!(read(alone.path("root/ran")).as_deref(), Some("ran\n"));
}

/// A mark that goes too early lets a hook run twice.
#[test]
fn a_mark_stays_as_long_as_its_run() {
    let alone = Alone::new("marks");
    let root = alone.path("root");
    let argv = does("echo ran >>ran", "Add-Content ran ran");
    let (_, first) = alone.started("e1", &root, &argv);
    alone.ended(&first);
    let age = |once: &str| {
        let mark = alone.here(&format!("once/{once}"));
        if cfg!(windows) {
            let set = does("", &format!("(Get-Item '{mark}').LastWriteTime = (Get-Date).AddHours(-5)"));
            assert!(Command::new(&set[0]).args(&set[1..]).status().unwrap().success());
        } else {
            assert!(Command::new("touch").args(["-h", "-t", "202001010000", &mark]).status().unwrap().success());
        }
    };
    age("e1");
    let quick = does("true", "exit 0");
    let next = |once: &str| {
        let (_, number) = alone.started(once, &root, &quick);
        alone.ended(&number);
        number
    };
    let tidy = |number: &str| std::fs::write(alone.here("runs/.next"), number).unwrap();
    tidy("16\n");
    next("e2");
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(alone.started("e1", &root, &argv).1, first);
    assert_eq!(read(alone.path("root/ran")).as_deref(), Some("ran\n"));
    // And it goes after it.
    std::fs::remove_dir_all(alone.here(&format!("runs/{first}"))).unwrap();
    tidy("32\n");
    next("e3");
    wait("the mark goes", || std::fs::symlink_metadata(alone.here("once/e1")).is_err().then_some(()));
    assert!(std::fs::symlink_metadata(alone.here("once/e2")).is_ok());
}

/// Those who took a number and died before they made its folder, and before their command began.
#[test]
fn a_number_that_nobody_uses_is_no_running_command() {
    let alone = Alone::new("taken");
    std::fs::create_dir_all(alone.here("going")).unwrap();
    let long_ago = std::time::SystemTime::now() - Duration::from_secs(90);
    for number in 1..=40 {
        let file = std::fs::File::create(alone.here(&format!("going/{number}"))).unwrap();
        file.set_modified(long_ago).unwrap();
    }
    let (word, number) = alone.started("e1", &alone.path("root"), &does("true", "exit 0"));
    assert_eq!((word.as_str(), number.as_str()), ("started", "41"));
    alone.ended(&number);
    wait("none is left", || (alone.count("going") == 0).then_some(()));
}

/// A command that starts opens its pipes while somebody removes all.
#[cfg(unix)]
#[test]
fn nothing_goes_on_when_the_folder_goes_at_the_start() {
    let alone = Alone::new("goes");
    let state = alone.path("s");
    for round in 0..100 {
        alone.started("e1", &alone.path("root"), &does("true", ""));
        std::thread::sleep(Duration::from_micros(round % 20 * 500));
        while Path::new(&state).exists() {
            let _ = std::fs::remove_dir_all(&state);
        }
    }
    nothing_is_left(&alone);
}

/// PowerShell reads a path with brackets as a pattern, and that is the name of the other one.
#[test]
fn a_session_with_brackets_is_no_other() {
    let alone = Alone::new("brackets");
    let argv = does("echo $APOLLO_PLUGIN_ID", "$env:APOLLO_PLUGIN_ID");
    let args = alone.start("e1", &alone.path("root"), &argv);
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let says = |session: &str, args: &[&str]| {
        let output = alone.command(args).env("APC_SESSION", session).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    for session in ["s1", "s[1]"] {
        let run = |file: &str| read(alone.path(&format!("s/apollo.hooks/sessions/{session}/runs/1/{file}")));
        assert!(says(session, &args).starts_with("started 1 "));
        wait("it ends", || run("code"));
        assert_eq!(run("out").as_deref(), Some("x\n"));
        std::fs::create_dir_all(alone.path(&format!("s/apollo.hooks/sessions/{session}/tables"))).unwrap();
        std::fs::write(alone.path(&format!("s/apollo.hooks/sessions/{session}/tables/tui")), session).unwrap();
        assert!(says(session, &["logs", "99", "9"]).starts_with("1 "));
        assert!(says(session, &["tables"]).ends_with(session));
    }
    std::fs::write(alone.path("s/apollo.hooks/sessions/s[1]/tables/tui"), "").unwrap();
    says("s[1]", &["leave", "tui"]);
    assert_eq!(read(alone.path("s/apollo.hooks/sessions/s1/tables/tui")).as_deref(), Some("s1"));
    assert!(!Path::new(&alone.path("s/apollo.hooks/sessions/s[1]/tables")).exists());
}

/// No system starts a program with so much, however often this tries.
#[test]
fn a_hook_that_gets_too_much_fails_once_and_stops_no_other() {
    let alone = Alone::new("much");
    let much = "a".repeat(if cfg!(windows) { 40_000 } else { 3_000_000 });
    let event = |name: &str, more: &str| {
        format!(r#"{{"event":{{"event":"{name}","data":{{"type":"{name}","workspace_id":"w1"{more}}}}}}}"#)
    };
    let noted = format!(
        r#"{{"waiting":{{"1-a":{},"2-a":{}}}}}"#,
        event("workspace_created", &format!(r#","text":"{much}""#)),
        event("workspace_focused", "")
    );
    alone.core(r#"{"seq":1,"terminals":[]}"#, "", &noted, "null");
    let events = ["workspace.created", "workspace.focused"];
    alone.set(&[alone.plugin("a", "config", &events, &does("echo $APOLLO_PLUGIN_EVENT", "$env:APOLLO_PLUGIN_EVENT"))]);
    let follow = alone.follows();
    assert_eq!(alone.ended("2"), "0\n");
    assert_eq!(alone.run("2/out").as_deref(), Some("workspace.focused\n"));
    // It is not the hook that failed, and the list says so.
    assert_eq!(alone.ended("1"), "long\n");
    let why = "what this command gets is too long for this system, so it did not run\n";
    assert_eq!((alone.run("1/out").unwrap_or_default().as_str(), alone.run("1/err").as_deref()), ("", Some(why)));
    let said = alone.says(&["logs", "2", "9"]);
    assert_eq!((said.split(' ').nth(3), said.ends_with(why)), (Some("long"), true), "{said}");
    std::thread::sleep(NEXT_LOOK);
    assert_eq!((alone.count("once"), alone.run("3/about")), (2, None));
    drop(follow);
    nothing_is_left(&alone);
}

/// It ends with the code that a shell has for a program that it can not start.
#[test]
fn a_hook_that_fails_by_itself_does_not_get_too_much() {
    let alone = Alone::new("fails");
    let (_, number) = alone.started("e1", &alone.path("root"), &does("echo why >&2; exit 126", "exit 126"));
    assert_eq!(alone.ended(&number), "126\n");
    let why = if cfg!(windows) { "" } else { "why\n" };
    assert_eq!(alone.run(&format!("{number}/err")).as_deref(), Some(why));
}

const TAB: &str = r#"{"event":"tab_created","data":{"type":"tab_created","tab_id":"w1:t1","workspace_id":"w1"}}"#;

/// Core dies and this script lives on. A new core has the layout, and nothing that was only in its memory.
#[test]
fn a_change_that_waited_when_core_died_is_heard() {
    let alone = Alone::new("waited");
    // The layout has version 1 now: the first change is written, and the second one never was.
    let noted = format!(r#"{{"waiting":{{"1-a":{{"layout":1,"event":{TAB}}},"2-a":{{"layout":2,"event":{TAB}}}}}}}"#);
    let snapshot = r#"{"seq":1,"terminals":[]}"#;
    alone.core(snapshot, "", &noted, "null");
    alone.set(&[alone.plugin("a", "config", &["tab.created"], &does("echo $APOLLO_TAB_ID", "$env:APOLLO_TAB_ID"))]);
    let follow = alone.follows();
    wait("the script looked", || alone.told());
    std::fs::write(alone.path("forgot"), "").unwrap();
    std::fs::remove_file(alone.path("told")).unwrap();
    alone.tells(snapshot);
    let told = wait("it looked again", || alone.told());
    assert_eq!(told["waiting"]["1-a"], serde_json::json!({"terminal": "", "layout": 1, "event": event_of_tab()}));
    assert_eq!(alone.run("1/about"), None, "a client can still write its change");
    std::fs::write(alone.path("clock"), "1020000\n").unwrap();
    alone.tells(snapshot);
    assert_eq!(alone.ended("1"), "0\n");
    assert_eq!(alone.run("1/out").as_deref(), Some("w1:t1\n"));
    wait("nothing waits", || alone.told().filter(|told| told["waiting"] == serde_json::json!({})));
    alone.tells(snapshot);
    std::thread::sleep(NEXT_LOOK);
    assert_eq!((alone.count("once"), alone.run("2/about")), (1, None));
    drop(follow);
    nothing_is_left(&alone);
}

fn event_of_tab() -> serde_json::Value {
    serde_json::from_str(TAB).unwrap()
}

/// Core died while it stopped, and the last program ends when the next core is there already. Or it ends
/// long after that: then it lived on, and nothing begins.
#[test]
fn a_session_begins_when_the_last_program_from_before_ends_soon() {
    for (name, soon) in [("soon", true), ("late", false)] {
        let alone = Alone::new(name);
        let terminal = r#"{"address":"t1","pid":7,"created_ms":1,"labels":{"apollo.pane":"w1:p1"}}"#;
        let noted = format!(r#"{{"waiting":{{"1-a":{{"event":{TAB}}}}}}}"#);
        alone.core(&format!(r#"{{"seq":1,"terminals":[{terminal}]}}"#), terminal, &noted, "null");
        let argv = does("echo $APOLLO_PLUGIN_EVENT", "$env:APOLLO_PLUGIN_EVENT");
        alone.set(&[alone.plugin("a", "config", &["startup", "tab.created"], &argv)]);
        let follow = alone.follows();
        // The others do not wait for that.
        assert_eq!(alone.ended("1"), "0\n");
        assert_eq!(alone.run("1/out").as_deref(), Some("tab.created\n"));
        let told = alone.told().unwrap();
        assert_eq!((&told["started"], &told["begun"]["tui"]), (&false.into(), &false.into()));
        std::fs::write(alone.path("gone"), "").unwrap();
        if !soon {
            std::fs::write(alone.path("long"), "").unwrap();
        }
        alone.tells(r#"{"params":{"seq":2,"type":"lost","terminal":"t1","data":{"reason":"signaled"}}}"#);
        wait("it knows", || alone.told().filter(|told| told["started"] == true && told["begun"]["tui"] == true));
        if soon {
            assert_eq!(alone.ended("2"), "0\n");
            assert_eq!(alone.run("2/out").as_deref(), Some("startup\n"));
        }
        std::thread::sleep(NEXT_LOOK);
        assert_eq!(alone.count("once"), if soon { 2 } else { 1 });
        drop(follow);
        nothing_is_left(&alone);
    }
}

#[test]
fn plugins_whose_names_differ_in_their_case_both_run() {
    let alone = Alone::new("case");
    alone.core(r#"{"seq":1,"terminals":[]}"#, "", "null", "null");
    let argv = does("echo $APOLLO_PLUGIN_ID", "$env:APOLLO_PLUGIN_ID");
    alone.set(&[alone.plugin("foo", "config", &["startup"], &argv)]);
    let table = Table::of("app", &[alone.plugin("Foo", "config", &["startup"], &argv)], cfg!(windows));
    std::fs::write(alone.here("tables/app"), table.file(6)).unwrap();
    let follow = alone.follows();
    let mut said = ["1", "2"].map(|number| {
        alone.ended(number);
        alone.run(&format!("{number}/out")).unwrap()
    });
    said.sort();
    assert_eq!(said, ["Foo\n", "foo\n"]);
    drop(follow);
}

/// What core tells, while its list of terminals is always further.
fn told(
    name: &str,
    events: &str,
    terminals: &str,
    layout: &str,
    hooks: &[&str],
    count: usize,
) -> Vec<(String, String)> {
    let alone = Alone::new(name);
    alone.core(events, terminals, "null", layout);
    let argv = does("printf %s \"$APOLLO_PLUGIN_EVENT_JSON\"", "[Console]::Write($env:APOLLO_PLUGIN_EVENT_JSON)");
    alone.set(&[alone.plugin("a", "config", hooks, &argv)]);
    let follow = alone.follows();
    for number in 1..=count {
        alone.ended(&number.to_string());
    }
    std::thread::sleep(NEXT_LOOK);
    drop(follow);
    let runs = (1..).map_while(|number| alone.run(&format!("{number}/out")));
    let said = runs.map(|out| {
        let event: serde_json::Value = serde_json::from_str(&out).unwrap();
        let text = |value: &serde_json::Value| value.as_str().unwrap_or_default().to_owned();
        (text(&event["data"]["pane_id"]), text(&event["data"]["agent_status"]))
    });
    said.collect()
}

#[test]
fn a_turn_ends_once_when_core_is_further_than_what_it_tells() {
    let labels = r#""address":"t1","turn":1,"cwd":"/","labels":{"apollo.pane":"w1:p1"}"#;
    let status = |state: &str| {
        let status = format!(r#"{{"status":{{"state":"{state}","app":"claude"}}}}"#);
        format!(r#"{{"params":{{"seq":2,"type":"status","terminal":"t1","data":{status}}}}}"#)
    };
    let events = [
        format!(r#"{{"seq":1,"terminals":[{{{labels},"status":null}}]}}"#),
        status("working"),
        status("blocked"),
        status("idle"),
    ];
    let now = format!(r#"{{{labels},"status":{{"state":"idle","app":"claude"}}}}"#);
    let said = told("turn", &events.join("\n"), &now, "null", &["pane.agent_status_changed"], 3);
    let said: Vec<_> = said.iter().map(|(_, status)| status.as_str()).collect();
    assert_eq!(said, ["working", "blocked", "done"]);
}

/// Core forgot the terminal, and the client its pane.
#[test]
fn the_end_of_a_pane_with_an_agent_is_heard() {
    let events = r#"{"seq":1,"terminals":[{"address":"t1","turn":1,"cwd":"/","labels":{"apollo.pane":"w1:p1"},"status":{"state":"idle","app":"claude"}},{"address":"t2","state":"finished","reason":"exited","cwd":"/","labels":{"apollo.pane":"w1:p2"}}]}
{"params":{"seq":2,"type":"status","terminal":"t1","data":{"status":null}}}
{"params":{"seq":3,"type":"finished","terminal":"t1","data":{"reason":"exited"}}}
{"params":{"seq":4,"type":"finished","terminal":"t3","data":{"reason":"killed"}}}"#;
    let said = told("end", events, "", r#"{"workspaces":[]}"#, &["pane.exited"], 1);
    assert_eq!(said, [("w1:p1".to_owned(), String::new())]);
    // The pane is still there, and no client has noted its terminal. gawk 5.3.2 broke here, which is
    // the awk of Ubuntu 26.04.
    let layout = r#"{"workspaces":[{"id":"w1","cwd":"/","tabs":[{"id":"w1:t1","panes":{"w1:p1":{}}}]}]}"#;
    let said = told("end2", events, "", layout, &["pane.exited"], 1);
    assert_eq!(said, [("w1:p1".to_owned(), String::new())]);
}

/// As when Windows uses UTF-8 for all programs. What .NET writes there begins with a mark.
#[cfg(windows)]
#[test]
fn core_is_asked_in_plain_text_when_the_console_has_utf_8() {
    let alone = Alone::new("mark");
    alone.core(r#"{"seq":1,"terminals":[]}"#, "", "null", "null");
    alone.set(&[alone.plugin("a", "config", &["startup"], &does("", "exit 0"))]);
    alone.says(&["tables"]);
    let words = [
        powershell(),
        vec!["-File".into(), alone.path(&format!("s/apollo.hooks/hooks-{VERSION}.ps1")), "follow".into()],
    ]
    .concat();
    let line = words.iter().map(|word| format!("\"{word}\"")).collect::<Vec<_>>().join(" ");
    alone.program("follow", "", &format!("@chcp 65001 >nul\r\n@{line}\r\n"));
    let mut own = Command::new("cmd.exe");
    own.args(["/d", "/c"]).arg(alone.path("follow.cmd"));
    for (name, value) in alone.command(&["follow"]).get_envs() {
        if let Some(value) = value {
            own.env(name, value);
        }
    }
    let follow = Follows(own.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    assert_eq!(alone.ended("1"), "0\n");
    drop(follow);
}
