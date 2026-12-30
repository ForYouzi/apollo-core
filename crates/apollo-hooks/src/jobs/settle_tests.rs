//! The script comes to its place also when another client removes the folder at that moment.

use std::os::unix::fs::PermissionsExt as _;
use std::process::Command;

#[test]
fn a_folder_that_goes_while_the_script_is_put_there_is_made_again() {
    let root = std::env::temp_dir().join(format!("apollo settle {}", std::process::id()));
    let (bin, base) = (root.join("bin"), root.join("s/apollo.hooks"));
    std::fs::create_dir_all(&bin).unwrap();
    // As one that leaves between the two steps: the first folders are gone as soon as they are there.
    let mkdir = "#!/bin/sh\n/bin/mkdir \"$@\"\necho x >>\"$HOME/made\"\n[ \"$(wc -l <\"$HOME/made\")\" -gt 3 ] || rmdir \"$HOME/s/apollo.hooks\"\n";
    std::fs::write(bin.join("mkdir"), mkdir).unwrap();
    std::fs::set_permissions(bin.join("mkdir"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let shell = std::env::var("APOLLO_TEST_SHELL").unwrap_or_else(|_| "sh".to_owned());
    let output = Command::new(shell)
        .args(["-c", "eval \"$APOLLO_SCRIPT\"", "apollo-hooks", "tables"])
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("HOME", &root)
        .env("XDG_STATE_HOME", root.join("s"))
        .env("APOLLO_SCRIPT", super::SCRIPT)
        .output()
        .unwrap();
    let there = base.join(format!("hooks-{}.sh", super::VERSION)).exists();
    let _ = std::fs::remove_dir_all(&root);
    assert!(output.status.success() && there, "{output:?}");
}
