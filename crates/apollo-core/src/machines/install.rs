//! Putting this apc on another machine: a copy that survives a line that breaks, then a swap.

use super::*;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, mpsc};
use std::time::Instant;

/// For a command that only looks, one that swaps and restarts, and all of a copy.
const QUICK: Duration = Duration::from_secs(60);
const SWAP: Duration = Duration::from_secs(300);
const COPY: Duration = Duration::from_secs(600);
/// Tries in a row that bring nothing before a copy is given up.
const TRIES: u32 = 5;

/// What the swap prints once the new apc is in place, before it restarts core with it.
const RESTARTING: &str = "apollo-core-restarting";

/// Hears what an install does now: `downloading`, `copying` (with how much is there, in
/// percent), `restarting`.
pub type Step<'a> = &'a dyn Fn(&'static str, Option<u8>);

/// `uname -sm` as this binary names platforms: `linux x86_64`, `macos aarch64`.
fn platform(uname: &str) -> String {
    let mut words = uname.split_whitespace();
    let os = match words.next() {
        Some("Linux") => "linux",
        Some("Darwin") => "macos",
        // GnuWin32-style coreutils say `windows32` whatever the CPU; install_windows ignores the arch.
        Some(os) if os.starts_with("MINGW") || os.starts_with("MSYS") || os == "windows32" => "windows",
        other => other.unwrap_or("?"),
    };
    let arch = match words.next() {
        Some("arm64" | "aarch64") => "aarch64",
        Some("x86_64" | "amd64") => "x86_64",
        other => other.unwrap_or("?"),
    };
    format!("{os} {arch}")
}

fn last_line(b: &[u8]) -> String {
    String::from_utf8_lossy(b).lines().rfind(|l| !l.trim().is_empty()).unwrap_or_default().trim().to_string()
}

fn install_failed(why: String, hint: &str) -> RpcError {
    RpcError::new("install_failed", why, hint)
}

/// What a running command says meanwhile.
enum Heard<'a> {
    Line(&'a str),
    /// So much of its input was handed over.
    Sent(usize),
}

enum Said {
    Line(Vec<u8>),
    Sent(usize),
    OutEnds,
    Err(Vec<u8>),
}

/// Runs it to its end with `input` from byte `from` on, but no longer than `limit`.
fn run(
    mut cmd: Command,
    input: &Arc<Vec<u8>>,
    from: usize,
    limit: Duration,
    hear: &mut dyn FnMut(Heard),
) -> io::Result<Output> {
    use std::io::{BufRead, Read};
    let deadline = Instant::now() + limit;
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let (mut stdin, stdout, mut stderr) =
        (child.stdin.take().expect("piped"), child.stdout.take().expect("piped"), child.stderr.take().expect("piped"));
    let (said, says) = mpsc::channel();
    // Threads of their own: something it started can keep its pipes after it was ended.
    let (sent, input) = (said.clone(), input.clone());
    std::thread::spawn(move || {
        let mut done = 0;
        for piece in input[from..].chunks(64 << 10) {
            if stdin.write_all(piece).is_err() {
                return;
            }
            done += piece.len();
            let _ = sent.send(Said::Sent(done));
        }
    });
    let printed = said.clone();
    std::thread::spawn(move || {
        let mut lines = io::BufReader::new(stdout);
        let mut line = Vec::new();
        while let Ok(1..) = lines.read_until(b'\n', &mut line) {
            let _ = printed.send(Said::Line(std::mem::take(&mut line)));
        }
        let _ = printed.send(Said::OutEnds);
    });
    std::thread::spawn(move || {
        let mut all = Vec::new();
        let _ = stderr.read_to_end(&mut all);
        let _ = said.send(Said::Err(all));
    });
    let (mut out, mut err, mut open) = (Vec::new(), Vec::new(), 2);
    while open > 0 {
        match says.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Said::Line(line)) => {
                hear(Heard::Line(String::from_utf8_lossy(&line).trim()));
                out.extend(line);
            }
            Ok(Said::Sent(bytes)) => hear(Heard::Sent(bytes)),
            Ok(Said::OutEnds) => open -= 1,
            Ok(Said::Err(all)) => {
                err = all;
                open -= 1;
            }
            Err(_) => break,
        }
    }
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Output { status, stdout: out, stderr: err });
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(io::ErrorKind::TimedOut, format!("no end within {} s", limit.as_secs())));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The machine an apc goes to.
#[derive(Clone, Copy)]
struct There<'a> {
    paths: &'a crate::paths::Paths,
    to: Reach<'a>,
}

impl There<'_> {
    /// Runs `command` there as its login shell takes it (riding the shared login).
    fn talk(
        &self,
        command: &str,
        input: &Arc<Vec<u8>>,
        from: usize,
        limit: Duration,
        hear: &mut dyn FnMut(Heard),
    ) -> Result<Output, RpcError> {
        let mut options = OPTIONS.to_vec();
        if !input.is_empty() {
            options.push("Compression=yes");
        }
        let cmd = self.to.command(self.paths, &options, command)?;
        let out = run(cmd, input, from, limit, hear).map_err(|e| unreachable(self.to, &e.to_string()))?;
        // Never a question here: a core has nobody to answer it.
        if !out.status.success() && wants_login(&String::from_utf8_lossy(&out.stderr)) {
            return Err(needs_login(self.to));
        }
        Ok(out)
    }

    fn ask(&self, command: &str) -> Result<Output, RpcError> {
        self.talk(command, &Arc::default(), 0, QUICK, &mut |_| ())
    }

    /// The last line `command` printed there, if it went well.
    fn answer(&self, command: &str) -> Result<String, RpcError> {
        let out = self.ask(command)?;
        match out.status.success() {
            true => Ok(last_line(&out.stdout)),
            false => Err(install_failed(self.why(&out), "nothing was changed there")),
        }
    }

    /// Why a command there failed, also when nobody says so.
    fn why(&self, out: &Output) -> String {
        let (target, said) = (self.to.target, last_line(&out.stderr));
        match out.status.code() {
            _ if !said.is_empty() => format!("on {target}: {said}"),
            None | Some(0 | 255) => format!("the connection to {target} broke"),
            Some(code) => format!("on {target}: it ended with code {code} and said nothing"),
        }
    }
}

/// Whether the line broke, and not the command: ssh ends with 255, some wrappers with any code.
fn line_broke(out: &Output) -> bool {
    matches!(out.status.code(), None | Some(255)) || last_line(&out.stderr).is_empty()
}

/// Copies this very apc to `target` (same OS and CPU only), swaps it in at
/// ~/.local/bin/apc (adding `apc` beside it only if there is none),
/// and restarts apc there in `session`, so terminals there keep running.
/// Returns what the installed one says it is.
pub fn install(
    paths: &crate::paths::Paths,
    to: Reach,
    session: Option<&str>,
    step: Step<'_>,
) -> Result<String, RpcError> {
    check_target(to)?;
    // A core runs on after an update swapped its file: that build is not this one.
    let replaced =
        || RpcError::new("refused", "apc was replaced here since its core started", "first run: apc server restart");
    if !crate::client::exe_unchanged() {
        return Err(replaced());
    }
    let target = to.target;
    if let Some(s) = session {
        check_name(s)?;
    }
    let there = There { paths, to };
    let here = format!("{} {}", std::env::consts::OS, std::env::consts::ARCH);
    let probe = there.ask("uname -sm")?;
    let system = platform(&last_line(&probe.stdout));
    let windows = if probe.status.success() {
        system.starts_with("windows ")
    } else {
        let native = there.ask("cmd /d /c \"echo apollo-core-windows\"")?;
        native.status.success() && last_line(&native.stdout) == "apollo-core-windows"
    };
    if windows {
        if to.via {
            return Err(install_failed(format!("{target} runs Windows"), "install apc there yourself"));
        }
        WINDOWS.lock().unwrap_or_else(|p| p.into_inner()).push(target.to_string());
        return install_windows(there, session, step);
    }
    if !probe.status.success() {
        return Err(install_failed(there.why(&probe), "nothing was changed there"));
    }
    // One line, whatever another program answers; no answer is no leave to go on.
    let ask = r#"sh -c 'p="$HOME/.local/bin/apc"; if [ -e "$p" ] || [ -L "$p" ]; then echo "has $("$p" --version 2> /dev/null | head -n 1)"; else echo none; fi'"#;
    refuse_over(target, &there.answer(ask)?)?;
    // Same OS and CPU: this very apc. Else this version's released build for it.
    let scratch = crate::releases::Scratch::new()?;
    let macos = system.starts_with("macos ");
    let bundle = !macos || there.answer("id -u")? != "0";
    let current = crate::client::exe()
        .and_then(|path| path.canonicalize())
        .map_err(|e| RpcError::internal(format!("cannot find this apc: {e}")))?;
    let same = system == here && (bundle || !current.ends_with("Apollo Core.app/Contents/MacOS/apc"));
    let bin = if same {
        current
    } else {
        step("downloading", None);
        let version = env!("CARGO_PKG_VERSION");
        let not_released = |_| {
            install_failed(
                format!("{target} is {system}, and apc {version} has no release to download"),
                "install apc there yourself",
            )
        };
        let m = crate::releases::manifest(Some(version), &scratch.0).map_err(not_released)?;
        crate::releases::download(&m, &system.replace(' ', "-"), &scratch.0, bundle)?
    };
    step("copying", Some(0));
    let (bytes, bundled) = install_payload(&bin, &scratch.0)?;
    if same && !crate::client::exe_unchanged() {
        return Err(replaced());
    }
    if macos && !bundled {
        there.answer(
            "sh -c 'case $(readlink \"$HOME/.local/bin/apc\" || true) in */Contents/MacOS/apc) \
             echo \"a bundled remote core needs a complete bundle; run apc update on that machine\" >&2; exit 5;; esac'",
        )?;
    }
    let copy = Copy {
        there,
        name: format!(".apc.new.{}", crate::platform::random_hex()),
        hash: crate::network::chain::hex_encode(aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &bytes).as_ref()),
        bytes: Arc::new(bytes),
        bundled,
        session: session.map(|s| format!("APC_SESSION={s} ")).unwrap_or_default(),
        started: Instant::now(),
        step,
    };
    let installed = copy.install();
    if installed.is_err() {
        // Over a new connection: the one it was on may be gone, and its shell with it.
        let _ = there.ask(&format!("sh -c 'rm -f \"$HOME/.local/bin/{}\"'", copy.name));
    }
    installed
}

/// One copy, in a file that is its own: `~/.local/bin/.apc.new.<hex>`, for its owner only.
struct Copy<'a> {
    there: There<'a>,
    name: String,
    bytes: Arc<Vec<u8>>,
    hash: String,
    /// It is a macOS bundle in a tar.
    bundled: bool,
    session: String,
    started: Instant,
    step: Step<'a>,
}

/// Every try writes the right bytes at their own place, so one that isn't quite dead yet
/// does no harm to the next.
const BLOCK: usize = 4096;

fn worth_another(tries_for_nothing: u32, spent: Duration) -> bool {
    tries_for_nothing < TRIES && spent < COPY
}

impl Copy<'_> {
    fn install(&self) -> Result<String, RpcError> {
        let (mut broke, mut in_place) = (0, false);
        loop {
            if !in_place {
                self.send(broke > 0)?;
            }
            let command = if in_place { restart_line(&self.session) } else { self.swap_line() };
            let out = self.there.talk(&command, &Arc::default(), 0, SWAP, &mut |heard| {
                if matches!(heard, Heard::Line(RESTARTING)) {
                    in_place = true;
                    (self.step)("restarting", None);
                }
            });
            let hint = if in_place {
                "the new apc is in place there, but its core may still be the old one"
            } else {
                "nothing was changed there"
            };
            let why = match out {
                Ok(out) if out.status.success() && last_line(&out.stdout).starts_with("apollo-core ") => {
                    return Ok(last_line(&out.stdout));
                }
                Ok(out) if !line_broke(&out) => return Err(install_failed(self.there.why(&out), hint)),
                Ok(out) => self.there.why(&out),
                Err(e) if e.kind == "needs_login" => return Err(e),
                Err(e) => e.message,
            };
            broke += 1;
            if !worth_another(broke, self.started.elapsed()) {
                let hint = if in_place { hint } else { "the new apc may be in place there; try again" };
                return Err(install_failed(format!("{why} while putting the new apc in place"), hint));
            }
            self.pause(broke);
        }
    }

    fn pause(&self, tries: u32) {
        std::thread::sleep(Duration::from_secs(tries.into()).min(crate::remote::reconnect_max()));
    }

    /// Sends it until all of it is there: after a line that broke, only the rest.
    fn send(&self, again: bool) -> Result<(), RpcError> {
        let all = self.bytes.len();
        let mut have = if again { self.size().unwrap_or(0) } else { 0 };
        let (mut nothing, mut shown) = (0, None);
        let mut show = |bytes: usize| {
            let percent = (bytes.min(all) * 100 / all.max(1)) as u8;
            if shown.replace(percent) != Some(percent) {
                (self.step)("copying", Some(percent));
            }
        };
        while have < all {
            show(have);
            let from = have / BLOCK * BLOCK;
            let left = COPY.saturating_sub(self.started.elapsed());
            let out = self.there.talk(&self.part_line(from), &self.bytes, from, left, &mut |heard| {
                if let Heard::Sent(bytes) = heard {
                    show(from + bytes);
                }
            });
            let (there, why) = match out {
                Ok(out) if out.status.success() => (last_line(&out.stdout).parse().ok(), self.there.why(&out)),
                Ok(out) => (None, self.there.why(&out)),
                Err(e) if e.kind == "needs_login" => return Err(e),
                Err(e) => (None, e.message),
            };
            let Some(there) = there.or_else(|| self.size()) else {
                nothing += 1;
                self.go_on(nothing, have, &why)?;
                continue;
            };
            nothing = if there > have { 0 } else { nothing + 1 };
            have = there;
            if have < all {
                self.go_on(nothing, have, &why)?;
            }
        }
        Ok(())
    }

    /// Before another try: whether one is worth it, and a rest after one for nothing.
    fn go_on(&self, nothing: u32, have: usize, why: &str) -> Result<(), RpcError> {
        if !worth_another(nothing, self.started.elapsed()) {
            let mb = |bytes: usize| bytes as f64 / 1e6;
            let message = format!("{why} while copying ({:.1} of {:.1} MB)", mb(have), mb(self.bytes.len()));
            return Err(install_failed(message, "nothing was changed there; try again"));
        }
        if nothing > 0 {
            self.pause(nothing);
        }
        Ok(())
    }

    /// How much of it is there.
    fn size(&self) -> Option<usize> {
        let name = &self.name;
        let command = format!(
            "sh -c 't=\"$HOME/.local/bin/{name}\"; [ -e \"$t\" ] || {{ echo 0; exit; }}; echo $(($(wc -c < \"$t\")))'"
        );
        self.there.answer(&command).ok()?.parse().ok()
    }

    /// Writes what it reads into the file from byte `from` on, and prints the size it has then.
    fn part_line(&self, from: usize) -> String {
        let (name, seek) = (&self.name, from / BLOCK);
        format!(
            "sh -c 'd=\"$HOME/.local/bin\"; t=\"$d/{name}\"; mkdir -p \"$d\" || exit 1; umask 077; \
             e=$(dd of=\"$t\" bs={BLOCK} seek={seek} conv=notrunc 2>&1) || {{ echo \"$e\" | head -n 1 >&2; exit 1; }}; \
             echo $(($(wc -c < \"$t\")))'"
        )
    }

    /// Checks the whole file, tries it, puts it in place and restarts core with it. The file is
    /// gone after it, whatever happens. Quoted: a home folder can have spaces.
    fn swap_line(&self) -> String {
        let Copy { name, hash, session, .. } = self;
        let size = self.bytes.len();
        let check = format!(
            "s=$({{ sha256sum \"$t\" || shasum -a 256 \"$t\" || openssl dgst -sha256 \"$t\"; }} 2> /dev/null) || :; \
             [ -n \"$s\" ] || [ $(($(wc -c < \"$t\"))) -ne {size} ] || s={hash}; \
             case \"$s\" in *{hash}*) ;; *) echo \"the copy arrived damaged\" >&2; exit 3;; esac"
        );
        let put = if self.bundled {
            "tar -xf \"$t\" -C \"$x\"; b=\"$x/Apollo Core.app/Contents/MacOS/apc\"; \
             \"$b\" --apc-install-bundle \"$b\" \"$d/apc\""
        } else {
            "chmod 755 \"$t\"; \"$t\" --version > /dev/null || { echo \"this apc does not run there\" >&2; exit 4; }; \
             mv -f \"$t\" \"$d/apc\""
        };
        let scratch = if self.bundled { "x=$(mktemp -d); " } else { "" };
        // From the restart on, a line that breaks stops nothing: caught, not ignored, or core and
        // its programs would inherit that.
        format!(
            "sh -c 'set -e; d=\"$HOME/.local/bin\"; t=\"$d/{name}\"; x=\"$t\"; trap \"rm -rf \\\"\\$t\\\" \\\"\\$x\\\"\" EXIT; \
             trap \"exit 1\" HUP INT TERM PIPE; {check}; {scratch}{put}; trap : HUP PIPE; echo {RESTARTING} || :; \
             {session}\"$d/apc\" server restart > /dev/null; \"$d/apc\" --version'"
        )
    }
}

fn restart_line(session: &str) -> String {
    format!("sh -c 'a=\"$HOME/.local/bin/apc\"; {session}\"$a\" server restart > /dev/null && \"$a\" --version'")
}

/// Never over another program called apc, nor over a newer one of ours.
fn refuse_over(target: &str, installed: &str) -> Result<(), RpcError> {
    if installed == "none" {
        return Ok(());
    }
    let ours = env!("CARGO_PKG_VERSION");
    let Some(theirs) = installed.strip_prefix("has apollo-core ") else {
        let message = format!("~/.local/bin/apc on {target} is another program");
        return Err(RpcError::new("refused", message, "move it there first"));
    };
    if crate::releases::older(ours, theirs) {
        let message = format!("{target} has {theirs}, newer than {ours} here");
        return Err(RpcError::new("refused", message, "run apc update here first"));
    }
    Ok(())
}

fn install_payload(bin: &Path, scratch: &Path) -> Result<(Vec<u8>, bool), RpcError> {
    let bundled = bin.ends_with("Apollo Core.app/Contents/MacOS/apc");
    let path = if bundled {
        let root = bin.parent().unwrap().parent().unwrap().parent().unwrap();
        let archive = scratch.join("core-bundle.tar");
        let status = Command::new("tar")
            .arg("-cf")
            .arg(&archive)
            .arg("-C")
            .arg(root.parent().unwrap())
            .arg("Apollo Core.app")
            .env("COPYFILE_DISABLE", "1")
            .status()
            .map_err(|e| RpcError::internal(e.to_string()))?;
        if !status.success() {
            return Err(RpcError::internal("cannot pack the core bundle"));
        }
        archive
    } else {
        bin.to_path_buf()
    };
    let bytes = std::fs::read(path).map_err(|e| RpcError::internal(e.to_string()))?;
    Ok((bytes, bundled))
}

/// Windows there: this version's release zip and the installer go to its
/// home folder, and the installer runs from them (no download there). It
/// swaps an apc already there the planned way, so its terminals keep running.
fn install_windows(there: There, session: Option<&str>, step: Step<'_>) -> Result<String, RpcError> {
    let target = there.to.target;
    step("downloading", None);
    let scratch = crate::releases::Scratch::new()?;
    let version = env!("CARGO_PKG_VERSION");
    let m = crate::releases::manifest(Some(version), &scratch.0).map_err(|_| {
        install_failed(
            format!("{target} runs Windows, and apc {version} has no release to download"),
            "install apc there yourself",
        )
    })?;
    let zip = crate::releases::fetch(&m, "windows-x86_64", &scratch.0)?;
    let script = scratch.0.join("apc-install.ps1");
    std::fs::write(&script, include_str!("../../../../distribution/install.ps1"))
        .map_err(|e| RpcError::internal(e.to_string()))?;
    std::fs::copy(&zip, scratch.0.join("apc-install.zip")).map_err(|e| RpcError::internal(e.to_string()))?;
    step("copying", None);
    let mut scp = Command::new("scp");
    crate::platform::no_window(&mut scp);
    scp.arg("-q");
    #[cfg(unix)]
    scp.arg("-o")
        .arg(format!("ControlPath={}", control_path(there.paths, target).display()))
        .args(["-o", "ControlMaster=no"]);
    scp.args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=10"]);
    scp.arg(scratch.0.join("apc-install.zip")).arg(&script).arg(format!("{target}:"));
    let out =
        run(scp, &Arc::default(), 0, COPY, &mut |_| ()).map_err(|e| unreachable(there.to, &format!("scp: {e}")))?;
    if !out.status.success() {
        return Err(install_failed(
            format!("{} while copying apc there", there.why(&out)),
            "nothing was changed there",
        ));
    }
    // No quotes or $ in it: cmd and PowerShell read it the same.
    let session = session.map(|s| format!(" {s}")).unwrap_or_default();
    step("restarting", None);
    let command =
        format!("powershell -NoProfile -ExecutionPolicy Bypass -File apc-install.ps1 apc-install.zip{session}");
    let out = there.talk(&command, &Arc::default(), 0, SWAP, &mut |_| ())?;
    if !out.status.success() {
        return Err(install_failed(there.why(&out), "apc there may have been replaced; try again"));
    }
    there.answer(&format!("{WINDOWS_APC} --version"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_system_is_named_like_the_releases() {
        assert_eq!(platform("Darwin arm64"), "macos aarch64");
        assert_eq!(platform("Linux x86_64"), "linux x86_64");
        assert_eq!(platform("MINGW64_NT-10.0 x86_64"), "windows x86_64");
        assert_eq!(platform("MSYS_NT-10.0 x86_64"), "windows x86_64");
        // GnuWin32-style coreutils (Chocolatey's uname.exe) on 64-bit Windows.
        assert_eq!(platform("windows32 i686-pc"), "windows i686-pc");
    }

    #[test]
    fn a_copy_ends_after_five_tries_for_nothing_or_ten_minutes() {
        assert!(worth_another(4, Duration::from_secs(599)));
        assert!(!worth_another(5, Duration::ZERO) && !worth_another(0, Duration::from_secs(600)));
    }

    #[cfg(unix)]
    #[test]
    fn a_command_that_hangs_is_ended() {
        // Something it started keeps its pipes.
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 3 & sleep 3"]);
        let start = Instant::now();
        let end = run(cmd, &Arc::default(), 0, Duration::from_millis(100), &mut |_| ());
        assert_eq!(end.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[cfg(unix)]
    #[test]
    fn an_install_works_in_a_home_with_spaces_and_removes_only_its_own_file() {
        use std::os::unix::process::CommandExt;
        let root = crate::test_tmp().join(format!("apc-home-{}", crate::platform::random_hex()));
        let bin = root.join("a home/.local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        for theirs in [root.join("a"), bin.join(".apc.new.1-backup")] {
            std::fs::write(theirs, "theirs").unwrap();
        }
        let sh = |line: &str, input: &[u8]| {
            let mut sh = Command::new("sh");
            sh.arg("-c").arg(line).env("HOME", root.join("a home")).process_group(0);
            let mut sh = sh.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
            sh.stdin.take().unwrap().write_all(input).unwrap();
            sh
        };
        let said = |sh: std::process::Child| {
            let out = sh.wait_with_output().unwrap();
            (out.status.code(), String::from_utf8(out.stdout).unwrap())
        };
        let paths = crate::paths::Paths::from_env().unwrap();
        let copy = |bytes: &[u8], name: &str| Copy {
            there: There { paths: &paths, to: Reach { target: "x", via: false } },
            name: name.into(),
            hash: crate::network::chain::hex_encode(
                aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, bytes).as_ref(),
            ),
            bytes: Arc::new(bytes.to_vec()),
            bundled: false,
            session: "APC_SESSION=x ".into(),
            started: Instant::now(),
            step: &|_, _| (),
        };
        let program = format!("#!/bin/sh\n#{}\necho apollo-core 9.9.9\n", "-".repeat(BLOCK)).into_bytes();
        let new = copy(&program, ".apc.new.1");

        // In two parts, the first cut inside a block.
        assert_eq!(said(sh(&new.part_line(0), &program[..BLOCK + 10])), (Some(0), format!("{}\n", BLOCK + 10)));
        let mode = std::os::unix::fs::PermissionsExt::mode(&bin.join(".apc.new.1").metadata().unwrap().permissions());
        assert_eq!(mode & 0o777, 0o600);
        let all = (Some(0), format!("{}\n", program.len()));
        assert_eq!(said(sh(&new.part_line(BLOCK), &program[BLOCK..])), all);
        assert_eq!(said(sh(&new.swap_line(), b"")), (Some(0), format!("{RESTARTING}\napollo-core 9.9.9\n")));
        assert_eq!(std::fs::read(bin.join("apc")).unwrap(), program);

        // Another byte is another file.
        let mut other = program.clone();
        *other.last_mut().unwrap() = b' ';
        said(sh(&new.part_line(0), &other));
        assert_eq!(said(sh(&new.swap_line(), b"")), (Some(3), String::new()));

        // Its shell is ended while it tries the new one.
        let waits = "#!/bin/sh\ntouch \"$HOME/tried\"\nsleep 5\n".as_bytes();
        let ended = copy(waits, ".apc.new.2");
        said(sh(&ended.part_line(0), waits));
        let shell = sh(&ended.swap_line(), b"");
        while !root.join("a home/tried").exists() {
            std::thread::sleep(Duration::from_millis(10));
        }
        unsafe { libc::kill(-(shell.id() as i32), libc::SIGHUP) };
        assert_ne!(said(shell).0, Some(0));
        assert_eq!(std::fs::read(bin.join("apc")).unwrap(), program, "nothing swapped");
        while bin.join(".apc.new.2").exists() {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(std::fs::read_dir(&bin).unwrap().count(), 2, "nothing left, nothing else gone");
        assert!(root.join("a").exists());
        std::fs::remove_dir_all(root).unwrap();
    }
}
