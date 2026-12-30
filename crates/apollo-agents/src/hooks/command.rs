use std::borrow::Cow;

use super::Machine;
use crate::agent::{Os, basename, lookup_name};

pub(super) fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

/// Starts a hook with an interpreter, so that the file needs no mark of a program.
fn with_shell(shell: &str, path: &str, action: Option<&str>) -> String {
    let action = action.map(|action| format!(" {action}")).unwrap_or_default();
    format!("{shell} {}{action}", shell_single_quote(path))
}

/// PowerShell by its path: an agent runs the command in the folder of a project, and there `cmd` would
/// take a program of the project with this name. With slashes and no quotes `cmd`, Git Bash and
/// PowerShell can all read it.
fn powershell(machine: &Machine) -> String {
    let plain = |root: &&str| root.chars().all(|ch| ch.is_ascii_alphanumeric() || r":\/._-".contains(ch));
    let root = machine.variable("SystemRoot").filter(plain).unwrap_or("C:/Windows").replace('\\', "/");
    format!("{root}/System32/WindowsPowerShell/v1.0/powershell.exe -NoProfile -ExecutionPolicy Bypass")
}

/// How an agent on this machine starts a hook. The shells of Windows read a path in quotes each in their
/// own way, and some agents lose the quotes. So PowerShell gets its line as base64, where all read the same.
pub(super) fn hook_command(machine: &Machine, path: &str, action: Option<&str>) -> String {
    if machine.os != Os::Windows {
        return with_shell("bash", path, action);
    }
    let action = action.map(|action| format!(" {action}")).unwrap_or_default();
    let script = format!("$ProgressPreference='SilentlyContinue'; & {}{action}", powershell_quote(path));
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    // Without this format PowerShell reads what the agent sends, before the hook can.
    format!("{} -InputFormat None {ENCODED} {}", powershell(machine), base64(&bytes))
}

const ENCODED: &str = "-EncodedCommand";

/// PowerShell takes each of these for a quote.
fn powershell_quote(value: &str) -> String {
    let mut text = String::from("'");
    for ch in value.chars() {
        if matches!(ch, '\'' | '\u{2018}'..='\u{201b}') {
            text.push(ch);
        }
        text.push(ch);
    }
    text.push('\'');
    text
}

/// What a command does, with the line that PowerShell gets as base64 in a form that can be read.
pub(super) fn words_of(command: &str) -> Cow<'_, str> {
    let encoded = command.split_once(ENCODED).and_then(|(_, encoded)| from_base64(encoded.trim()));
    let Some(bytes) = encoded else {
        return command.into();
    };
    let (units, _) = bytes.as_chunks::<2>();
    let units: Vec<u16> = units.iter().map(|unit| u16::from_le_bytes(*unit)).collect();
    String::from_utf16_lossy(&units).into()
}

/// Whether PowerShell starts this hook here, in the words of any version.
pub(super) fn is_hook_command(command: &str, path: &str) -> bool {
    let program = command.split_whitespace().next().unwrap_or_default();
    let words = words_of(command);
    lookup_name(basename(program)) == "powershell"
        && (words.contains(&powershell_quote(path)) || words.contains(&format!("\"{path}\"")))
}

pub(super) fn plain_shell_command(machine: &Machine, path: &str, action: &str) -> String {
    if machine.os == Os::Windows {
        hook_command(machine, path, Some(action))
    } else {
        with_shell("sh", path, Some(action))
    }
}

const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn from_base64(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(text.len() / 4 * 3);
    let (mut bits, mut count) = (0_u32, 0);
    for digit in text.trim_end_matches('=').bytes() {
        let at = DIGITS.iter().position(|known| *known == digit)?;
        bits = bits << 6 | at as u32;
        count += 6;
        if count >= 8 {
            count -= 8;
            bytes.push((bits >> count) as u8);
        }
    }
    Some(bytes)
}

fn base64(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let bits = chunk.iter().enumerate().fold(0, |bits, (at, byte)| bits | u32::from(*byte) << (16 - 8 * at));
        for at in 0..4 {
            text.push(if at <= chunk.len() { DIGITS[(bits >> (18 - 6 * at) & 63) as usize] as char } else { '=' });
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn machine(os: Os, root: Option<&str>) -> Machine {
        let env = root.map(|root| ("SystemRoot".to_owned(), root.to_owned())).into_iter().collect();
        Machine { os, home: String::new(), env }
    }

    #[test]
    fn powershell_is_that_of_the_system() {
        for (root, there) in [
            (None, "C:/Windows/"),
            (Some(r"C:\WINDOWS"), "C:/WINDOWS/"),
            (Some(r"D:\Win"), "D:/Win/"),
            (Some("C:\\a & calc"), "C:/Windows/"),
        ] {
            let command = hook_command(&machine(Os::Windows, root), "x", None);
            assert!(
                command.starts_with(&format!("{there}System32/WindowsPowerShell/v1.0/powershell.exe -No")),
                "{command}"
            );
        }
    }

    #[test]
    fn a_command_can_be_encoded_for_powershell() {
        let machine = machine(Os::Windows, None);
        for (path, quoted) in [
            (r"C:\Users\O'Neil λ\App Data\hook.ps1", r"'C:\Users\O''Neil λ\App Data\hook.ps1'"),
            (r"C:\$env:X`a%PATH%&b\hook.ps1", r"'C:\$env:X`a%PATH%&b\hook.ps1'"),
            ("C:\\a\u{2019}b\\hook.ps1", "'C:\\a\u{2019}\u{2019}b\\hook.ps1'"),
        ] {
            let command = hook_command(&machine, path, Some("session"));
            // Nothing in it means something to a shell.
            assert!(command.chars().all(|ch| ch.is_ascii_alphanumeric() || " :/._-+=".contains(ch)), "{command}");
            assert_eq!(words_of(&command), format!("$ProgressPreference='SilentlyContinue'; & {quoted} session"));
            assert!(is_hook_command(&command, path));
            assert!(!is_hook_command(&command, r"C:\other.ps1"));
            for old in ["powershell", "C:/Windows/System32/WindowsPowerShell/v1.0/powershell.exe"] {
                let old = format!("{old} -NoProfile -ExecutionPolicy Bypass -File \"{path}\" session");
                assert!(is_hook_command(&old, path), "{old}");
            }
            assert!(!is_hook_command(&format!("notepad.exe \"{path}\""), path));
        }
        for (bytes, text) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foobar", "Zm9vYmFy")] {
            assert_eq!(base64(bytes.as_bytes()), text);
            assert_eq!(from_base64(text).unwrap(), bytes.as_bytes());
        }
        assert_eq!(from_base64("a b"), None);
    }

    #[test]
    fn a_path_keeps_its_quotes() {
        assert_eq!(
            hook_command(&machine(Os::Linux, None), "/home/o'neil/a b.sh", Some("session")),
            r#"bash '/home/o'"'"'neil/a b.sh' session"#
        );
    }

    /// In the shells that agents start it with, in a project with a program of the same name, with what the
    /// agent sends, and in a folder whose name says something to each of the shells.
    #[cfg(windows)]
    #[test]
    fn a_program_of_the_project_never_starts() {
        use std::io::Write;
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};

        const SENT: &str = "{\"path\": \"C:\\\\\u{e4} \u{3bb}\"}\nsecond";
        let system = std::env::var("SystemRoot").unwrap() + r"\System32";
        for name in ["plain", "a b", "$env:X $(1)", "a`b", "%PATH% %", "a&b", "it's"] {
            let folder =
                std::env::temp_dir().join(format!("apollo hook {}", std::process::id())).join(name.replace(':', ""));
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::copy(format!(r"{system}\whoami.exe"), folder.join("powershell.exe")).unwrap();
            let hook = folder.join("hook.ps1");
            // It reads its input like the real one, and answers in letters that no code page changes.
            let script = "param([string]$Action)\n\
                $reader = New-Object System.IO.StreamReader([Console]::OpenStandardInput(), [System.Text.Encoding]::UTF8)\n\
                $bytes = [System.Text.Encoding]::UTF8.GetBytes($reader.ReadToEnd())\n\
                [Console]::Out.Write(\"hook $Action $([Convert]::ToBase64String($bytes))\")\n\
                exit 0\n";
            std::fs::write(&hook, script).unwrap();
            let machine = machine(Os::Windows, std::env::var("SystemRoot").ok().as_deref());
            let line = hook_command(&machine, hook.to_str().unwrap(), Some("session"));
            let mut cmd = Command::new(format!(r"{system}\cmd.exe"));
            cmd.raw_arg(format!("/d /s /c \"{line}\""));
            let mut bash = Command::new(r"C:\Program Files\Git\bin\bash.exe");
            bash.args(["-c", &line]);
            let mut powershell = Command::new(format!(r"{system}\WindowsPowerShell\v1.0\powershell.exe"));
            powershell.args(["-NoProfile", "-InputFormat", "None", "-Command", &line]);
            for mut shell in [cmd, bash, powershell] {
                shell.current_dir(&folder).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
                let Ok(mut child) = shell.spawn() else { continue };
                child.stdin.take().unwrap().write_all(SENT.as_bytes()).unwrap();
                let done = child.wait_with_output().unwrap();
                let said = String::from_utf8_lossy(&done.stdout).into_owned();
                assert_eq!(said.trim(), format!("hook session {}", base64(SENT.as_bytes())), "{shell:?}: {done:?}");
                assert!(done.status.success(), "{shell:?}: {done:?}");
            }
        }
        std::fs::remove_dir_all(std::env::temp_dir().join(format!("apollo hook {}", std::process::id()))).unwrap();
    }
}
