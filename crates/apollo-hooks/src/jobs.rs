//! The jobs of the script that end soon. Each is one `machine.exec`.

use std::collections::BTreeMap;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::Serialize;
use serde_json::json;

use crate::table::{About, Listed, Table, listed, mark};
use crate::{Error, Hooks, SHORT};

pub(crate) const SCRIPT: &str = include_str!("hooks.sh");
/// The same for Windows.
pub(crate) const WINDOWS_SCRIPT: &str = include_str!("hooks.ps1");
/// The version of the scripts. One that is newer on a computer stays there.
pub const VERSION: u64 = 3;
/// PowerShell reads its arguments and the script from its input: a variable of Windows has at most
/// 32,767 characters, and the script is longer.
pub(crate) const LOAD: &str = "$APOLLO_ARGS, $APOLLO_SCRIPT = (New-Object System.IO.StreamReader(\
    [Console]::OpenStandardInput(), [System.Text.Encoding]::UTF8)).ReadToEnd() -split [char]10, 2; \
    & ([scriptblock]::Create($APOLLO_SCRIPT))";

/// So many commands of plugins run at once in a session. More are only noted.
pub const MOST_AT_ONCE: usize = 32;
/// So much of each output stays, the beginning of it. The script keeps one byte more, so that a cut
/// can be seen.
pub const OUTPUT_MAX_BYTES: usize = 64 * 1024;
/// How long core's answer may take longer than the job.
const ANSWER: Duration = Duration::from_secs(20);
/// So many runs in one answer: core gives at most 8 MB.
const PAGE: usize = 30;

/// Where things are on the computer, which only that knows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Places {
    /// The folder in which programs have their state.
    pub state: String,
    /// What the script has there, for all clients. `apollo` in it is the stand-in for a computer
    /// without Apollo, on Windows `apollo.cmd`.
    pub base: String,
    /// The part of that for this session.
    pub session: String,
    /// The newest script that a client put there, and its version.
    pub script: String,
    pub version: u64,
}

/// A manifest on the computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub path: String,
    pub text: String,
}

/// A command of a plugin that a person starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    pub plugin: String,
    /// What a person knows it by.
    pub action: Option<String>,
    pub root: String,
    pub config: String,
    pub state: String,
    pub bin: Option<String>,
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Started {
    /// Counts the runs of a session.
    pub number: u64,
    pub since_ms: u64,
    /// [`MOST_AT_ONCE`] run already: it was only noted.
    pub refused: bool,
}

/// How a command is or was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Running,
    Code(i64),
    /// The computer went down, or somebody ended it.
    Lost,
    /// Too many ran, so it never did.
    Refused,
    /// What it gets is too long for its system, so it never ran. That is no fault of the command.
    TooLong,
}

/// What a command wrote.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Text {
    pub text: String,
    /// There was more after [`OUTPUT_MAX_BYTES`].
    pub is_cut: bool,
}

impl Text {
    /// The last lines, for a list.
    pub fn last_lines(&self, most: usize) -> String {
        let lines: Vec<_> = self.text.lines().collect();
        lines[lines.len().saturating_sub(most)..].join("\n")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub number: u64,
    /// `None`: a client noted something that this one can't read.
    pub about: Option<About>,
    pub started_ms: u64,
    pub ended_ms: Option<u64>,
    pub end: End,
    pub stdout: Text,
    pub stderr: Text,
}

/// What a job wrote, and its exit code. `None`: it was ended.
struct Wrote {
    code: Option<i64>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl Wrote {
    /// What it printed, or why it failed.
    fn printed(self) -> Result<Vec<u8>, Error> {
        if self.code == Some(0) {
            return Ok(self.stdout);
        }
        let said = String::from_utf8_lossy(&self.stderr).trim().to_owned();
        Err(Error::failed(match self.code {
            _ if !said.is_empty() => said,
            Some(code) => format!("it failed with exit code {code}"),
            None => "it was ended".to_owned(),
        }))
    }

    fn lines(self) -> Result<Vec<String>, Error> {
        let output = self.printed()?;
        Ok(String::from_utf8_lossy(&output).lines().map(str::to_owned).collect())
    }
}

impl Hooks<'_> {
    fn job(&self, job: &str, args: &[&str], env: &BTreeMap<String, String>, limit: Duration) -> Result<Wrote, Error> {
        let words = [&[job], args].concat();
        let mut variables: BTreeMap<&str, &str> =
            env.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect();
        let mut input = None;
        let argv = if self.is_windows() {
            input = Some(format!("{}\n{WINDOWS_SCRIPT}", json!(words)));
            self.powershell().into_iter().chain(["-Command", LOAD].map(str::to_owned)).collect()
        } else {
            variables.insert("APOLLO_SCRIPT", SCRIPT);
            let run = ["/bin/sh", "-c", "eval \"$APOLLO_SCRIPT\"", "apollo-hooks"];
            run.into_iter().chain(words).map(str::to_owned).collect::<Vec<_>>()
        };
        let mut params = json!({
            "argv": argv,
            "env": variables,
            // What `start` starts goes on.
            "keep_background": true,
            "timeout": limit.as_secs(),
        });
        if let Some(input) = input {
            params["input"] = json!(BASE64.encode(input));
        }
        let answer = self.core.ask("machine.exec", params, limit + ANSWER)?;
        if answer["truncated"] == true {
            return Err(Error::failed("the script wrote too much"));
        }
        let bytes = |name: &str| {
            let text = answer[name].as_str().unwrap_or_default();
            BASE64.decode(text).map_err(|_| Error::unreadable())
        };
        Ok(Wrote { code: answer["code"].as_i64(), stdout: bytes("stdout")?, stderr: bytes("stderr")? })
    }

    fn short(&self, job: &str, args: &[&str]) -> Result<Wrote, Error> {
        self.job(job, args, &BTreeMap::new(), SHORT)
    }

    /// Where things are.
    pub fn places(&self) -> Result<Places, Error> {
        Ok(self.manifests(&[])?.0)
    }

    /// Where things are, and the table of each client.
    pub(crate) fn tables(&self) -> Result<(Places, BTreeMap<String, Vec<u8>>), Error> {
        let output = self.short("tables", &[])?.printed()?;
        let mut answer = Answer(&output);
        let places = answer.places().ok_or_else(Error::unreadable)?;
        let mut tables = BTreeMap::new();
        while let Some(client) = answer.line() {
            let size = answer.line().and_then(|size| size.parse().ok()).ok_or_else(Error::unreadable)?;
            tables.insert(client, answer.bytes(size).ok_or_else(Error::unreadable)?.to_vec());
        }
        Ok((places, tables))
    }

    /// Every hook of every client, and whether it runs.
    pub fn hooks(&self) -> Result<Vec<Listed>, Error> {
        let (_, tables) = self.tables()?;
        let tables = tables.values().map(|file| Table::read(file, self.is_windows()));
        Ok(listed(tables.collect::<Result<_, _>>()?))
    }

    pub(crate) fn leave(&self) -> Result<(), Error> {
        self.short("leave", &[self.client])?.printed().map(drop)
    }

    /// Reads manifests, each given by its path or its folder. `None`: there is none.
    pub fn manifests(&self, paths: &[&str]) -> Result<(Places, Vec<Option<Found>>), Error> {
        let output = self.short("manifests", paths)?.printed()?;
        let mut answer = Answer(&output);
        let places = answer.places().ok_or_else(Error::unreadable)?;
        let manifests = paths.iter().map(|_| {
            let path = answer.line()?;
            let Ok(size) = answer.line()?.parse() else { return Some(None) };
            let text = answer.bytes(size)?;
            Some(Some(Found { path, text: String::from_utf8_lossy(text).into_owned() }))
        });
        let manifests = manifests.collect::<Option<_>>().ok_or_else(Error::unreadable)?;
        Ok((places, manifests))
    }

    /// Starts a command, which goes on without this process. `once` says what for, in letters,
    /// digits and `-`: a second start with the same words starts nothing and gives the first one.
    /// An error of core says nothing about whether it started.
    pub fn start(&self, once: &str, command: &Command) -> Result<Started, Error> {
        let about = About {
            client: self.client.to_owned(),
            plugin: command.plugin.clone(),
            root: command.root.clone(),
            action: command.action.clone(),
            argv: command.argv.clone(),
            ..About::default()
        };
        let about = json!(about).to_string();
        let once = format!("{once}-{}", mark(&command.plugin, "action", 0));
        let bin = command.bin.as_deref().unwrap_or_default();
        let mut args =
            vec![once.as_str(), &command.plugin, &command.root, &command.config, &command.state, bin, &about];
        args.extend(command.argv.iter().map(String::as_str));
        let start = || self.job("start", &args, &command.env, SHORT);
        // When an answer got lost, the second try says what became of the first one.
        let lines = start().or_else(|_| start())?.lines()?;
        let words: Vec<_> = lines.first().map(|line| line.split(' ').collect()).unwrap_or_default();
        let [word, number, since] = words[..] else { return Err(Error::unreadable()) };
        Ok(Started {
            number: number.parse().map_err(|_| Error::unreadable())?,
            since_ms: seconds(since).ok_or_else(Error::unreadable)?,
            refused: word == "limit",
        })
    }

    /// The last runs of this session, or those of one plugin, the oldest first. Of each plugin the
    /// last 200 are kept, and none longer than 30 days.
    pub fn runs(&self, plugin: Option<&str>, limit: usize) -> Result<Vec<Run>, Error> {
        let mut runs = Vec::new();
        let mut before = u64::from(u32::MAX);
        while runs.len() < limit {
            let most = PAGE.min(limit - runs.len());
            let (from, count) = (before.to_string(), most.to_string());
            let mut args = vec![from.as_str(), count.as_str()];
            args.extend(plugin);
            let output = self.short("logs", &args)?.printed()?;
            let mut answer = Answer(&output);
            let mut read = 0;
            while let Some(run) = answer.run() {
                before = before.min(run.number);
                runs.push(run);
                read += 1;
            }
            if read < most {
                break;
            }
        }
        runs.reverse();
        Ok(runs)
    }
}

fn seconds(text: &str) -> Option<u64> {
    text.parse::<u64>().ok().map(|seconds| seconds * 1000)
}

/// The output of a job: lines, and texts whose size a line gave.
struct Answer<'a>(&'a [u8]);

impl<'a> Answer<'a> {
    fn line(&mut self) -> Option<String> {
        let end = self.0.iter().position(|byte| *byte == b'\n')?;
        let line = String::from_utf8_lossy(&self.0[..end]).into_owned();
        self.0 = &self.0[end + 1..];
        Some(line)
    }

    fn bytes(&mut self, size: usize) -> Option<&'a [u8]> {
        let (bytes, rest) = self.0.split_at_checked(size)?;
        self.0 = rest;
        Some(bytes)
    }

    fn places(&mut self) -> Option<Places> {
        Some(Places {
            state: self.line()?,
            base: self.line()?,
            session: self.line()?,
            script: self.line()?,
            version: self.line()?.parse().ok()?,
        })
    }

    fn output(&mut self, size: &str) -> Option<Text> {
        let bytes = self.bytes(size.parse().ok()?)?;
        let kept = &bytes[..bytes.len().min(OUTPUT_MAX_BYTES)];
        Some(Text { text: String::from_utf8_lossy(kept).into_owned(), is_cut: bytes.len() > OUTPUT_MAX_BYTES })
    }

    fn run(&mut self) -> Option<Run> {
        let line = self.line()?;
        let words: Vec<_> = line.split(' ').collect();
        let [number, started, ended, code, out, err] = words[..] else { return None };
        let about = self.line()?;
        let (stdout, stderr) = (self.output(out)?, self.output(err)?);
        Some(Run {
            number: number.parse().ok()?,
            about: serde_json::from_str(&about).ok(),
            started_ms: seconds(started).unwrap_or(0),
            ended_ms: seconds(ended),
            end: match code {
                "-" => End::Running,
                "limit" => End::Refused,
                "long" => End::TooLong,
                code => code.parse().map_or(End::Lost, End::Code),
            },
            stdout,
            stderr,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scripts_say_the_same_as_this() {
        for script in [SCRIPT, WINDOWS_SCRIPT] {
            assert!(!script.contains('\r'), "a carriage return would break it");
        }
        for (name, value) in
            [("VERSION", VERSION as usize), ("MOST", MOST_AT_ONCE), ("KEPT", 200), ("OUTPUT", OUTPUT_MAX_BYTES + 1)]
        {
            assert!(SCRIPT.contains(&format!("\n{name}={value}\n")), "{name}");
            assert!(WINDOWS_SCRIPT.contains(&format!("\n${name} = {value}\n")), "{name}");
        }
    }

    /// Remembers what it was asked.
    struct Asked(std::cell::RefCell<Vec<serde_json::Value>>);

    impl crate::Core for Asked {
        fn ask(&self, _: &str, params: serde_json::Value, _: Duration) -> Result<serde_json::Value, Error> {
            self.0.borrow_mut().push(params);
            Err(Error::failed("asked"))
        }
    }

    #[test]
    fn nothing_is_too_long_for_its_system() {
        for (windows, most_variable, most_line) in [(Some(r"D:\Win"), 32_767, 8_191), (None, 128 * 1024, 128 * 1024)] {
            let core = Asked(Vec::new().into());
            let hooks = Hooks { core: &core, client: "tui", windows };
            // On every way to the script.
            assert!(hooks.look().is_err() && hooks.hooks().is_err() && hooks.runs(None, 9).is_err());
            assert!(hooks.manifests(&["a"]).is_err() && hooks.places().is_err());
            let asked = core.0.borrow();
            let runs: Vec<_> = asked.iter().filter(|params| params["argv"].is_array()).collect();
            assert_eq!(runs.len(), 4);
            for run in runs {
                for (name, value) in run["env"].as_object().unwrap() {
                    assert!(value.as_str().unwrap().encode_utf16().count() < most_variable, "{name}");
                }
                let argv = run["argv"].as_array().unwrap();
                let line: usize = argv.iter().map(|word| word.as_str().unwrap().len() + 3).sum();
                assert!(line < most_line);
                if windows.is_some() {
                    assert_eq!(argv[0], "D:/Win/System32/WindowsPowerShell/v1.0/powershell.exe");
                    let input = BASE64.decode(run["input"].as_str().unwrap()).unwrap();
                    assert!(input.ends_with(WINDOWS_SCRIPT.as_bytes()));
                }
            }
        }
        assert!(WINDOWS_SCRIPT.is_ascii(), "PowerShell reads its file in the code page of the computer");
    }

    #[test]
    fn runs_are_read_with_what_they_wrote() {
        let text =
            "7 100 101 3 4 2\n{\"client\":\"tui\",\"plugin\":\"a\"}\nab\ncno6 90 - - 0 0\nb\n5 80 - lost 0 0\nc\n";
        let mut answer = Answer(text.as_bytes());
        let run = answer.run().unwrap();
        assert_eq!((run.number, run.about.unwrap().plugin.as_str()), (7, "a"));
        assert_eq!((run.started_ms, run.ended_ms), (100_000, Some(101_000)));
        assert_eq!(run.end, End::Code(3));
        assert_eq!((run.stdout.last_lines(1).as_str(), run.stderr.text.as_str()), ("c", "no"));
        assert_eq!(answer.run().unwrap().end, End::Running);
        assert_eq!(answer.run().unwrap().end, End::Lost);
        assert!(answer.run().is_none());
        for (code, end) in [("126", End::Code(126)), ("limit", End::Refused), ("long", End::TooLong)] {
            assert_eq!(Answer(format!("1 1 1 {code} 0 0\n{{}}\n").as_bytes()).run().unwrap().end, end);
        }
        let long = format!("1 1 1 0 {} 0\n{{}}\n{}", OUTPUT_MAX_BYTES + 1, "x".repeat(OUTPUT_MAX_BYTES + 1));
        let cut = Answer(long.as_bytes()).run().unwrap().stdout;
        assert!(cut.is_cut && cut.text.len() == OUTPUT_MAX_BYTES);
    }
}

#[cfg(test)]
mod script_tests;
#[cfg(all(test, unix))]
mod settle_tests;
