//! `apc` and `hc` are one command: it speaks of itself by the name it was run as.
#![cfg(unix)]

mod common;

use common::*;

#[test]
fn the_command_speaks_of_itself_by_the_name_it_was_run_as() {
    let mut s = Session::new();
    let say = |s: &Session, arg: &str| String::from_utf8(s.hc(&[arg]).stdout).unwrap();
    let hc = ["--version", "--help", "--skill"].map(|arg| say(&s, arg));
    let apc = s.root.join("apc");
    std::os::unix::fs::symlink(&s.bin, &apc).unwrap();
    s.bin = apc;
    let [version, help, skill] = ["--version", "--help", "--skill"].map(|arg| say(&s, arg));
    assert_eq!(
        version.trim(),
        format!("apc {} (herdr-core {})", herdr_core::releases::RELEASE, env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(hc[0].trim(), format!("hc {}", env!("CARGO_PKG_VERSION")), "apps read this one");
    assert!(help.contains("Usage: apc <command>") && help.contains("  apc attach t3"), "{help}");
    assert!(hc[1].contains("Usage: hc <command>"));
    assert!(skill.starts_with("# apc: ") && skill.contains("apc wait --children any"), "{skill}");
    // What core types, and what an agent hands to a helper elsewhere, stays `hc`.
    for kept in [
        "`<hc from=\"t7 review\">...</hc>`",
        "reach=\"hc send t3 ...\"",
        "Report with hc send $HC_TERMINAL_ID",
        "`hc send <your address>`",
    ] {
        assert!(skill.contains(kept) && hc[2].contains(kept), "{kept}");
    }
    for text in [&hc[1], &hc[2]] {
        assert!(text.contains("apc"), "either name leads to the other: {text}");
    }
    assert_eq!(s.err(&["--json", "nope"]).1["error"]["hint"], "see `apc --help`");
    let usage = String::from_utf8(s.hc(&["run", "--help"]).stdout).unwrap();
    assert!(usage.contains("Usage: apc run") && !usage.contains("`hc "), "{usage}");
}
