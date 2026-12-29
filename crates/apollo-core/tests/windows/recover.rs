//! Recovery by hand and parking; the rest of it is in tests/recover.rs.

use super::*;

fn call(s: &Session, method: &str, params: Value) -> Result<Value, apollo_core::rpc::RpcError> {
    let (directory, prefix) = apollo_core::platform::endpoints(&s.root);
    let stream = apollo_core::platform::connect(&directory.join(format!("{prefix}{}.sock", s.name))).unwrap();
    apollo_core::client::call(&stream, method, params)
}

#[test]
fn a_parked_terminal_waits_until_a_client_recovers_it_where_it_says() {
    let s = Session::new();
    let sleeper = ["powershell", "-NoProfile", "-Command", "Write-Output old-text; Start-Sleep -Seconds 100"];
    let t = s.bg(&[&["--keep", "--recovery", "manual", "--"][..], &sleeper].concat());
    let auto = s.bg(&[&["--keep", "--"][..], &sleeper].concat());
    s.shows(&t, "old-text");
    let pid = s.json(&["get", &t])["pid"].as_u64().unwrap();
    let parked = call(&s, "terminal.park", json!({"terminals": [t]})).unwrap();
    assert_eq!(parked["terminals"][0]["waiting"], true, "{parked}");
    assert_eq!(parked["terminals"][0]["reason"], "parked", "{parked}");
    assert!(!alive(pid));
    assert!(s.json(&["get", &auto])["pid"].is_number());

    s.json(&["server", "stop"]);
    wait_until("the automatic one comes back", || s.json(&["get", &auto])["pid"].is_number());
    assert_eq!(s.json(&["get", &t])["waiting"], true);
    let error = call(&s, "terminal.recover", json!({"terminal": t, "cwd": s.root.join("gone")})).unwrap_err();
    assert_eq!((error.kind.as_str(), &error.more["cause"]), ("spawn_failed", &json!("no_folder")));
    let folder = s.root.join("here");
    std::fs::create_dir(&folder).unwrap();
    let print = "Write-Output \"in $(Split-Path -Leaf (Get-Location)) $env:SAID\"; Start-Sleep -Seconds 100";
    let recovered = call(
        &s,
        "terminal.recover",
        json!({"terminal": t, "argv": ["powershell", "-NoProfile", "-Command", print], "cwd": folder,
            "env": {"SAID": "hello"}}),
    )
    .unwrap();
    assert_eq!(recovered["waiting"], false, "{recovered}");
    s.shows(&t, "in here hello");
    assert_eq!(call(&s, "terminal.recover", json!({"terminal": t})).unwrap_err().kind, "refused");
}
