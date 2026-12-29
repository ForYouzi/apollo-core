//! Putting this apc on another machine: a copy that survives a line that breaks, then a swap.

use super::*;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, mpsc};
use std::time::Instant;

/// For a command that only looks, one that swaps and restarts, and all of a copy.
const QUICK: Duration = Duration::from_secs(60);
const SWAP: Duration = Duration::from_secs(300);
const COPY: Duration = Duration::from_secs(3600);
/// How long a try to copy may go without a byte.
const STILL: Duration = Duration::from_secs(60);
/// Tries in a row that bring nothing before a copy is given up.
const TRIES: u32 = 5;

/// What the swap prints once the new apc is in place, before it restarts core with it.
const RESTARTING: &str = "apollo-core-restarting";
/// What it says when nothing there makes a SHA-256: it is asked again to use cksum.
const NO_SHA: &str = "apollo-core-no-sha256";
/// What it says when something else is in core's place than at the start.
const CHANGED: &str = "another program took the place of ~/.local/bin/apollo-core meanwhile";
/// Shell that puts in `$now` which core is there, and in `$apc` what has the short name: none, or
/// what it says it is, on one line whatever another program answers. Before v0.0.2 there is only the
/// short name. Our own link that leads nowhere is nothing.
const LOOK: &str = r#"has() { p="$HOME/.local/bin/$1"; if [ -e "$p" ]; then echo "has $("$p" --version 2> /dev/null < /dev/null | head -n 1)"; elif [ -L "$p" ] && [ "$(readlink "$p")" != "$2" ]; then echo "has "; else echo none; fi; }; now=$(has apollo-core apc); apc=$(has apc apollo-core); case "$now $apc" in "none has apollo-core "*) now=$apc;; esac"#;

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

/// So much of what a command says is kept.
const SAID: usize = 1 << 20;

enum Said {
    Line(Vec<u8>),
    Sent(usize),
    OutEnds,
    Err(Vec<u8>),
}

/// Runs it to its end with `input` from byte `from` on, but no longer than `limit`, nor
/// longer than `still` after `hear` last found that something moved.
fn run(
    mut cmd: Command,
    input: &Arc<Vec<u8>>,
    from: usize,
    limit: Duration,
    still: Duration,
    hear: &mut dyn FnMut(Heard) -> bool,
) -> io::Result<Output> {
    use std::io::{BufRead, Read};
    let start = Instant::now();
    let mut deadline = start + limit.min(still);
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let (mut stdin, stdout, mut stderr) =
        (child.stdin.take().expect("piped"), child.stdout.take().expect("piped"), child.stderr.take().expect("piped"));
    let (said, says) = mpsc::channel();
    // Threads of their own: something it started can keep its pipes after it was ended.
    let (sent, input) = (said.clone(), input.clone());
    std::thread::spawn(move || {
        let mut done = 0;
        for piece in input[from..].chunks(4 << 10) {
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
        while let Ok(1..) = lines.by_ref().take(SAID as u64).read_until(b'\n', &mut line) {
            let _ = printed.send(Said::Line(std::mem::take(&mut line)));
        }
        let _ = printed.send(Said::OutEnds);
    });
    std::thread::spawn(move || {
        let mut all = Vec::new();
        let _ = stderr.by_ref().take(SAID as u64).read_to_end(&mut all);
        let _ = io::copy(&mut stderr, &mut io::sink());
        let _ = said.send(Said::Err(all));
    });
    let (mut out, mut err, mut open) = (Vec::new(), Vec::new(), 2);
    // Asked each time: a program that never stops talking must not talk its deadline away.
    while open > 0 && Instant::now() < deadline {
        let moved = match says.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Said::Line(line)) => {
                let moved = hear(Heard::Line(String::from_utf8_lossy(&line).trim()));
                if out.len() < SAID {
                    out.extend(line);
                }
                moved
            }
            Ok(Said::Sent(bytes)) => hear(Heard::Sent(bytes)),
            Ok(Said::OutEnds) => {
                open -= 1;
                false
            }
            Ok(Said::Err(all)) => {
                err = all;
                open -= 1;
                false
            }
            Err(_) => break,
        };
        if moved {
            deadline = (start + limit).min(Instant::now() + still);
        }
    }
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Output { status, stdout: out, stderr: err });
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let why = if deadline < start + limit {
                format!("not a byte for {} s", still.as_secs())
            } else {
                format!("no end within {} s", limit.as_secs())
            };
            return Err(io::Error::new(io::ErrorKind::TimedOut, why));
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
        hear: &mut dyn FnMut(Heard) -> bool,
    ) -> Result<Output, RpcError> {
        let mut options = OPTIONS.to_vec();
        if !input.is_empty() {
            options.push("Compression=yes");
        }
        let still = if input.is_empty() { limit } else { STILL };
        let cmd = self.to.command(self.paths, &options, command)?;
        let out = run(cmd, input, from, limit, still, hear).map_err(|e| unreachable(self.to, &e.to_string()))?;
        // Never a question here: a core has nobody to answer it.
        if !out.status.success() && wants_login(&String::from_utf8_lossy(&out.stderr)) {
            return Err(needs_login(self.to));
        }
        Ok(out)
    }

    fn ask(&self, command: &str) -> Result<Output, RpcError> {
        self.talk(command, &Arc::default(), 0, QUICK, &mut |_| false)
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

/// What an install left there.
pub struct Installed {
    /// What it says it is.
    pub version: String,
    /// `apc` there is another program and stays, so core only has its own name.
    pub apc_is_another: bool,
}

/// Copies this very core to `target` (same OS and CPU only), swaps it in at
/// ~/.local/bin/apollo-core with `apc` as a link to it beside it, unless that is another program,
/// and restarts core there in `session`, so terminals there keep running.
pub fn install(
    paths: &crate::paths::Paths,
    to: Reach,
    session: Option<&str>,
    step: Step<'_>,
) -> Result<Installed, RpcError> {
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
        let version = install_windows(there, session, step)?;
        return Ok(Installed { version, apc_is_another: false });
    }
    if !probe.status.success() {
        return Err(install_failed(there.why(&probe), "nothing was changed there"));
    }
    // No answer is no leave to go on.
    let was = there.answer(&format!("sh -c '{LOOK}; echo \"$now|$apc\"'"))?;
    let (was, apc) = was.split_once('|').unwrap_or((&was, ""));
    refuse_over(target, was)?;
    let apc_is_another = apc != "none" && !apc.starts_with("has apollo-core ");
    // Same OS and CPU: this very apc. Else this version's released build for it.
    let scratch = crate::releases::Scratch::new()?;
    let macos = system.starts_with("macos ");
    let bundle = !macos || there.answer("id -u")? != "0";
    let current = crate::client::exe()
        .and_then(|path| path.canonicalize())
        .map_err(|e| RpcError::internal(format!("cannot find this apc: {e}")))?;
    let same = system == here && (bundle || !in_bundle(&current));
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
            "sh -c 'd=\"$HOME/.local/bin\"; case \"$(readlink \"$d/apollo-core\"; readlink \"$d/apc\")\" in */Contents/MacOS/*) \
             echo \"a bundled remote core needs a complete bundle; run apc update on that machine\" >&2; exit 5;; esac'",
        )?;
    }
    let copy = Copy {
        there,
        name: format!(".apc.new.{}", crate::platform::random_hex()),
        hash: crate::network::chain::hex_encode(aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &bytes).as_ref()),
        bytes: Arc::new(bytes),
        bundled,
        was: was.into(),
        session: session.map(|s| format!("APC_SESSION={s} ")).unwrap_or_default(),
        started: Instant::now(),
        step,
    };
    let installed = copy.install();
    if installed.is_err() {
        // Over a new connection: the one it was on may be gone, and its shell with it.
        let _ = there.ask(&format!("sh -c 'rm -f \"$HOME/.local/bin/{}\"'", copy.name));
    }
    installed.map(|version| Installed { version, apc_is_another })
}

/// Whether this is the program in a macOS bundle.
fn in_bundle(exe: &Path) -> bool {
    exe.parent().is_some_and(|dir| dir.ends_with("Apollo Core.app/Contents/MacOS"))
}

/// One copy, in a file that is its own: `~/.local/bin/.apc.new.<hex>`, for its owner only.
struct Copy<'a> {
    there: There<'a>,
    name: String,
    bytes: Arc<Vec<u8>>,
    hash: String,
    /// It is a macOS bundle in a tar.
    bundled: bool,
    /// Which core was there before.
    was: String,
    session: String,
    started: Instant,
    step: Step<'a>,
}

/// Every try writes the right bytes at their own place, so one that isn't quite dead yet
/// does no harm to the next.
const BLOCK: usize = 4096;

/// What is left of the copy's time, and `more` for what comes after it.
fn time_left(spent: Duration, more: Duration) -> Duration {
    (COPY + more).saturating_sub(spent)
}

fn worth_another(tries_for_nothing: u32, spent: Duration) -> bool {
    tries_for_nothing < TRIES && spent < COPY
}

impl Copy<'_> {
    fn install(&self) -> Result<String, RpcError> {
        let (mut broke, mut in_place, mut sha) = (0, false, true);
        let mut again = false;
        loop {
            if !in_place {
                self.send(again)?;
            }
            again = true;
            let command = if in_place { restart_line(&self.session) } else { self.swap_line(sha, broke > 0) };
            let limit = SWAP.min(time_left(self.started.elapsed(), SWAP));
            let out = self.there.talk(&command, &Arc::default(), 0, limit, &mut |heard| {
                if matches!(heard, Heard::Line(RESTARTING)) {
                    in_place = true;
                    (self.step)("restarting", None);
                }
                false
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
                Ok(out) if sha && last_line(&out.stderr) == NO_SHA => {
                    sha = false;
                    continue;
                }
                Ok(out) if last_line(&out.stderr) == CHANGED => {
                    let target = self.there.to.target;
                    return Err(RpcError::new(
                        "refused",
                        format!("on {target}: {CHANGED}"),
                        "look there, then try again",
                    ));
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
        let (mut nothing, mut shown, mut most) = (0, None, 0);
        let mut show = |bytes: usize| {
            let percent = (bytes.min(all) * 100 / all.max(1)) as u8;
            if shown.replace(percent) != Some(percent) {
                (self.step)("copying", Some(percent));
            }
        };
        while have < all {
            show(have);
            let from = have / BLOCK * BLOCK;
            let left = time_left(self.started.elapsed(), Duration::ZERO);
            let out = self.there.talk(&self.part_line(from), &self.bytes, from, left, &mut |heard| {
                // ssh takes some ahead of the line: what arrives there counts too.
                let bytes = match heard {
                    Heard::Sent(bytes) => {
                        show(from + bytes);
                        return true;
                    }
                    Heard::Line(size) => size.parse().unwrap_or(0),
                };
                let moved = bytes > most;
                most = most.max(bytes);
                moved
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
        let limit = QUICK.min(time_left(self.started.elapsed(), Duration::ZERO));
        let out = self.there.talk(&command, &Arc::default(), 0, limit, &mut |_| false).ok()?;
        last_line(&out.stdout).parse().ok().filter(|_| out.status.success())
    }

    /// Writes what it reads into the file from byte `from` on, and prints the size it has, now
    /// and then and at the end. Parts of ours that nobody came back for go after a day.
    fn part_line(&self, from: usize) -> String {
        let (name, seek) = (&self.name, from / BLOCK);
        // The names we give, and the numbers v0.0.1 gave.
        let ours = format!(
            "\\( -name \".apc.new.{}\" -o -name \".apc.new.[0-9]*\" ! -name \".apc.new.*[!0-9]*\" \\)",
            "[0-9a-f]".repeat(32)
        );
        format!(
            "sh -c 'd=\"$HOME/.local/bin\"; t=\"$d/{name}\"; mkdir -p \"$d\" || exit 1; umask 077; \
             LC_ALL=C find \"$d/.\" ! -name . -prune -type f {ours} -mtime +0 -exec rm -f {{}} + 2> /dev/null; \
             (trap \"kill \\$!; wait; exit\" TERM; while :; do sleep 5 > /dev/null & wait $!; \
             echo $(($(wc -c < \"$t\"))) || exit; done) 2> /dev/null & w=$!; \
             e=$(dd of=\"$t\" bs={BLOCK} seek={seek} conv=notrunc 2>&1); r=$?; kill $w; wait $w; \
             [ $r = 0 ] || {{ echo \"$e\" | head -n 1 >&2; exit 1; }}; echo $(($(wc -c < \"$t\")))'"
        )
    }

    /// Checks the whole file, tries it, puts it in place if what it replaces is still what was
    /// there, and restarts core with it. The file is gone after it, unless it asks for cksum.
    /// Quoted: a home folder can have spaces. `again`: ours may be in place from a try before.
    fn swap_line(&self, sha: bool, again: bool) -> String {
        let Copy { name, hash, session, was, .. } = self;
        let size = self.bytes.len();
        let check = if sha {
            format!(
                "s=$({{ sha256sum \"$t\" || shasum -a 256 \"$t\" || openssl dgst -sha256 \"$t\"; }} 2> /dev/null) || :; \
                 [ -n \"$s\" ] || {{ trap - EXIT; echo {NO_SHA} >&2; exit 7; }}; \
                 case \"$s\" in *{hash}*) ;; *) echo \"the copy arrived damaged\" >&2; exit 3;; esac"
            )
        } else {
            let sum = cksum(&self.bytes);
            format!(
                "set -- $(cksum < \"$t\" 2> /dev/null); \
                 [ -n \"$1\" ] || {{ echo \"no sha256sum, shasum, openssl or cksum to check the copy\" >&2; exit 3; }}; \
                 [ \"$1 $2\" = \"{sum} {size}\" ] || {{ echo \"the copy arrived damaged\" >&2; exit 3; }}"
            )
        };
        let ours = if again { concat!("|\"has apollo-core ", env!("CARGO_PKG_VERSION"), "\"") } else { "" };
        let look = format!("{LOOK}; case \"$now\" in \"{was}\"{ours}) ;; *) echo \"{CHANGED}\" >&2; exit 6;; esac");
        let ready = if self.bundled {
            "tar -xf \"$t\" -C \"$x\"; b=\"$x/Apollo Core.app/Contents/MacOS/apollo-core\""
        } else {
            "chmod 755 \"$t\"; \"$t\" --version > /dev/null || { echo \"this apc does not run there\" >&2; exit 4; }"
        };
        let put = if self.bundled {
            "\"$b\" --apc-install-bundle \"$b\" \"$d/apollo-core\""
        } else {
            "mv -f \"$t\" \"$d/apollo-core\"; \
             case \"$apc\" in none|\"has apollo-core \"*) ln -s apollo-core \"$t\"; mv -f \"$t\" \"$d/apc\";; esac"
        };
        let scratch = if self.bundled { "x=$(mktemp -d); " } else { "" };
        // From the restart on, a line that breaks stops nothing: caught, not ignored, or core and
        // its programs would inherit that.
        format!(
            "sh -c 'set -e; d=\"$HOME/.local/bin\"; t=\"$d/{name}\"; x=\"$t\"; trap \"rm -rf \\\"\\$t\\\" \\\"\\$x\\\"\" EXIT; \
             trap \"exit 1\" HUP INT TERM PIPE; {check}; {scratch}{ready}; {look}; {put}; trap : HUP PIPE; echo {RESTARTING} || :; \
             {session}\"$d/apollo-core\" server restart > /dev/null; \"$d/apollo-core\" --version'"
        )
    }
}

/// What POSIX `cksum` prints for these bytes: every such system has it.
fn cksum(bytes: &[u8]) -> u32 {
    let table: [u32; 256] = std::array::from_fn(|i| {
        (0..8).fold((i as u32) << 24, |crc, _| if crc >> 31 == 1 { crc << 1 ^ 0x04c1_1db7 } else { crc << 1 })
    });
    let size = bytes.len().to_le_bytes();
    let size = &size[..size.iter().rposition(|b| *b != 0).map_or(0, |at| at + 1)];
    !bytes.iter().chain(size).fold(0, |crc: u32, b| crc << 8 ^ table[(crc >> 24) as usize ^ *b as usize])
}

fn restart_line(session: &str) -> String {
    format!(
        "sh -c 'a=\"$HOME/.local/bin/apollo-core\"; {session}\"$a\" server restart > /dev/null && \"$a\" --version'"
    )
}

/// Never over another program called apollo-core, nor over a newer one of ours.
fn refuse_over(target: &str, installed: &str) -> Result<(), RpcError> {
    if installed == "none" {
        return Ok(());
    }
    let ours = env!("CARGO_PKG_VERSION");
    // Only a plain version: it also goes into a line of shell.
    let plain = |v: &&str| v.bytes().all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b));
    let Some(theirs) = installed.strip_prefix("has apollo-core ").filter(plain) else {
        let message = format!("~/.local/bin/apollo-core on {target} is another program");
        return Err(RpcError::new("refused", message, "move it there first"));
    };
    if crate::releases::older(ours, theirs) {
        let message = format!("{target} has {theirs}, newer than {ours} here");
        return Err(RpcError::new("refused", message, "run apc update here first"));
    }
    Ok(())
}

fn install_payload(bin: &Path, scratch: &Path) -> Result<(Vec<u8>, bool), RpcError> {
    let bundled = in_bundle(bin);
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
            .stderr(Stdio::null()) // core's is its log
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
    let out = run(scp, &Arc::default(), 0, COPY, COPY, &mut |_| false)
        .map_err(|e| unreachable(there.to, &format!("scp: {e}")))?;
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
    let out = there.talk(&command, &Arc::default(), 0, SWAP, &mut |_| false)?;
    if !out.status.success() {
        return Err(install_failed(there.why(&out), "apc there may have been replaced; try again"));
    }
    there.answer(&format!("{WINDOWS_EXE} --version"))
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
    fn a_copy_ends_after_five_tries_for_nothing_or_an_hour() {
        assert!(worth_another(4, Duration::from_secs(3599)));
        // The swap has its own limit after it, but no new hour.
        let second = Duration::from_secs(1);
        assert_eq!((time_left(COPY - second, Duration::ZERO), time_left(COPY + second, SWAP)), (second, SWAP - second));
        assert!(!worth_another(5, Duration::ZERO) && !worth_another(0, Duration::from_secs(3600)));
    }

    #[test]
    fn the_checksum_is_the_one_of_posix() {
        // `printf 123456789 | cksum`, `cksum < /dev/null`.
        assert_eq!((cksum(b"123456789"), cksum(b"")), (930_766_865, 4_294_967_295));
    }

    #[cfg(unix)]
    #[test]
    fn a_command_ends_at_its_limit_or_when_nothing_moves() {
        let sh = |script: &str, limit, still, moves: bool| {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", script]);
            let ms = Duration::from_millis;
            run(cmd, &Arc::default(), 0, ms(limit), ms(still), &mut |_| moves).map_err(|e| (e.kind(), e.to_string()))
        };
        let start = Instant::now();
        // Something it started keeps its pipes; it never stops talking, in lines or in one.
        for script in ["sleep 3 & sleep 3", "while :; do echo x; done", "while :; do printf x; done"] {
            assert_eq!(sh(script, 200, 200, true).unwrap_err().0, io::ErrorKind::TimedOut, "{script}");
        }
        assert!(start.elapsed() < Duration::from_secs(3));
        let slow = "for i in 1 2 3 4 5 6; do echo $i; sleep 0.2; done";
        assert!(sh(slow, 60_000, 1000, true).unwrap().status.success(), "slow but steady");
        assert!(sh(slow, 60_000, 500, false).unwrap_err().1.contains("not a byte"));
    }

    #[cfg(unix)]
    #[test]
    fn an_install_works_in_a_home_with_spaces_and_removes_only_its_own_file() {
        use std::os::unix::process::CommandExt;
        let root = crate::test_tmp().join(format!("apc-home-{}", crate::platform::random_hex()));
        let bin = root.join("a home/.local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let days = |n: u64| std::time::SystemTime::now() - Duration::from_secs(n * 86_400 + 60);
        for (theirs, age) in [
            (root.join("a"), 2),
            (bin.join(".apc.new.1-backup"), 2),
            (bin.join(".apc.new.77"), 1), // ours, and nobody came back for it
            (bin.join(".apc.new.78"), 0),
            (bin.join(".apc.new.0123456789abcdef0123456789abcdef"), 1),
            (bin.join(".apc.new.cafe"), 2), // no name we give
        ] {
            std::fs::write(&theirs, "theirs").unwrap();
            std::fs::File::options().write(true).open(theirs).unwrap().set_modified(days(age)).unwrap();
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
            was: "none".into(),
            session: "APC_SESSION=x ".into(),
            started: Instant::now(),
            step: &|_, _| (),
        };
        let program = format!("#!/bin/sh\n#{}\necho apollo-core 9.9.9\n", "-".repeat(BLOCK)).into_bytes();
        let new = copy(&program, ".apc.new.1");

        // In two parts, the first cut inside a block.
        assert_eq!(said(sh(&new.part_line(0), &program[..BLOCK + 10])), (Some(0), format!("{}\n", BLOCK + 10)));
        assert_eq!((bin.join(".apc.new.77").exists(), bin.join(".apc.new.78").exists()), (false, true));
        assert!(!bin.join(".apc.new.0123456789abcdef0123456789abcdef").exists());
        for theirs in [".apc.new.78", ".apc.new.cafe"] {
            std::fs::remove_file(bin.join(theirs)).unwrap();
        }
        // Nothing it started is left.
        for _ in 0..20 {
            let shell = sh(&new.part_line(0), &program[..BLOCK + 10]);
            let group = -(shell.id() as i32);
            said(shell);
            assert_eq!(unsafe { libc::kill(group, 0) }, -1);
        }
        let mode = std::os::unix::fs::PermissionsExt::mode(&bin.join(".apc.new.1").metadata().unwrap().permissions());
        assert_eq!(mode & 0o777, 0o600);
        let all = (Some(0), format!("{}\n", program.len()));
        assert_eq!(said(sh(&new.part_line(BLOCK), &program[BLOCK..])), all);
        assert_eq!(said(sh(&new.swap_line(true, false), b"")), (Some(0), format!("{RESTARTING}\napollo-core 9.9.9\n")));
        assert_eq!(std::fs::read(bin.join("apollo-core")).unwrap(), program);
        assert_eq!(std::fs::read_link(bin.join("apc")).unwrap(), Path::new("apollo-core"));

        // Another byte is another file.
        let mut other = program.clone();
        *other.last_mut().unwrap() = b' ';
        for sha in [true, false] {
            said(sh(&new.part_line(0), &other));
            assert_eq!(said(sh(&new.swap_line(sha, true), b"")), (Some(3), String::new()));
        }

        // Its shell is ended while it tries the new one.
        let waits = "#!/bin/sh\ntouch \"$HOME/tried\"\nsleep 5\n".as_bytes();
        let ended = Copy { was: "has apollo-core 9.9.9".into(), ..copy(waits, ".apc.new.2") };
        said(sh(&ended.part_line(0), waits));
        let shell = sh(&ended.swap_line(true, false), b"");
        while !root.join("a home/tried").exists() {
            std::thread::sleep(Duration::from_millis(10));
        }
        unsafe { libc::kill(-(shell.id() as i32), libc::SIGHUP) };
        assert_ne!(said(shell).0, Some(0));
        assert_eq!(std::fs::read(bin.join("apollo-core")).unwrap(), program, "nothing swapped");
        while bin.join(".apc.new.2").exists() {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(std::fs::read_dir(&bin).unwrap().count(), 3, "nothing left, nothing else gone");
        assert!(root.join("a").exists());
        std::fs::remove_dir_all(root).unwrap();
    }
}
