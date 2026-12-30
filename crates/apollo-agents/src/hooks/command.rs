use super::Machine;
use crate::agent::Os;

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

/// How an agent on this machine starts a hook.
pub(super) fn hook_command(machine: &Machine, path: &str, action: Option<&str>) -> String {
    if machine.os != Os::Windows {
        return with_shell("bash", path, action);
    }
    let action = action.map(|action| format!(" {action}")).unwrap_or_default();
    format!("{} -File \"{}\"{action}", powershell(machine), path.replace('"', "\\\""))
}

/// The same for agents that lose the quotes of a command on Windows.
pub(super) fn encoded_hook_command(machine: &Machine, path: &str, action: &str) -> String {
    if machine.os != Os::Windows {
        return hook_command(machine, path, Some(action));
    }
    let script = format!("& '{}' {action}", path.replace('\'', "''"));
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    format!("{} -EncodedCommand {}", powershell(machine), base64(&bytes))
}

pub(super) fn plain_shell_command(machine: &Machine, path: &str, action: &str) -> String {
    if machine.os == Os::Windows {
        hook_command(machine, path, Some(action))
    } else {
        with_shell("sh", path, Some(action))
    }
}

fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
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

    const POWERSHELL: &str =
        "C:/Windows/System32/WindowsPowerShell/v1.0/powershell.exe -NoProfile -ExecutionPolicy Bypass";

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
        let path = r"C:\Users\O'Neil λ\App Data\hooks\apollo-agent-state.ps1";
        let command = encoded_hook_command(&machine(Os::Windows, None), path, "session");
        let encoded = command.strip_prefix(&format!("{POWERSHELL} -EncodedCommand ")).unwrap();
        // `& 'C:\` in UTF-16.
        assert!(encoded.starts_with("JgAgACcAQwA6AFwA"), "{encoded}");
        for (bytes, text) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foobar", "Zm9vYmFy")] {
            assert_eq!(base64(bytes.as_bytes()), text);
        }
    }

    #[test]
    fn a_path_keeps_its_quotes() {
        assert_eq!(
            hook_command(&machine(Os::Linux, None), "/home/o'neil/a b.sh", Some("session")),
            r#"bash '/home/o'"'"'neil/a b.sh' session"#
        );
        assert_eq!(
            hook_command(&machine(Os::Windows, None), r"C:\a b\c.ps1", None),
            format!(r#"{POWERSHELL} -File "C:\a b\c.ps1""#)
        );
    }

    /// In the shells that agents start it with, and in a project with a program of the same name.
    #[cfg(windows)]
    #[test]
    fn a_program_of_the_project_never_starts() {
        use std::os::windows::process::CommandExt;
        use std::process::Command;

        let system = std::env::var("SystemRoot").unwrap() + r"\System32";
        let folder = std::env::temp_dir().join(format!("apollo hook {}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::copy(format!(r"{system}\whoami.exe"), folder.join("powershell.exe")).unwrap();
        let hook = folder.join("hook.ps1");
        std::fs::write(&hook, "param([string]$Action)\n[Console]::Out.Write(\"hook $Action\")\n").unwrap();
        let machine = machine(Os::Windows, std::env::var("SystemRoot").ok().as_deref());
        for command in [hook_command, |machine: &Machine, path: &str, action: Option<&str>| {
            encoded_hook_command(machine, path, action.unwrap())
        }] {
            let line = command(&machine, hook.to_str().unwrap(), Some("session"));
            let mut cmd = Command::new(format!(r"{system}\cmd.exe"));
            cmd.raw_arg(format!("/d /s /c \"{line}\""));
            let mut bash = Command::new(r"C:\Program Files\Git\bin\bash.exe");
            bash.args(["-c", &line]);
            let mut powershell = Command::new(format!(r"{system}\WindowsPowerShell\v1.0\powershell.exe"));
            powershell.args(["-NoProfile", "-Command", &line]);
            for mut shell in [cmd, bash, powershell] {
                let Ok(done) = shell.current_dir(&folder).output() else { continue };
                assert_eq!(String::from_utf8_lossy(&done.stdout).trim(), "hook session", "{shell:?}: {done:?}");
            }
        }
        std::fs::remove_dir_all(folder).unwrap();
    }
}
