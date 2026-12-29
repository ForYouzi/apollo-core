#![cfg(unix)]

mod common;

use apollo_core::wire;
use common::framed::{Framed, Viewer};
use common::*;
use serde_json::json;
use std::time::Duration;

#[test]
fn every_typing_viewer_and_the_observers_that_ask_get_the_grid_first() {
    let owner = Session::new();
    let t = run(&owner, &["sleep", "100"]);
    let _leader = Viewer::attach(&owner, &t, 80, 24, json!({}));
    let mut relay = Session::new();
    relay.env.push(fake_ssh(&relay, &[("owner", &owner)]));
    relay.json(&["machine", "add", "owner"]);
    let mut client = Session::new();
    client.env.push(fake_ssh(&client, &[("relay", &relay)]));
    client.json(&["machine", "add", "relay"]);
    for (session, terminal) in [(&owner, t.clone()), (&client, format!("relay/owner/{t}"))] {
        for (observe, requested) in [(true, true), (true, false), (false, false), (false, true)] {
            let mut conn = Framed::open(session);
            let reply = conn.call(
                "terminal.attach",
                json!({
                    "terminal": terminal, "cols": 80, "rows": 24,
                    "observe": observe, "resumed": true, "size_control": requested
                }),
            );
            let enabled = !observe || requested;
            assert_eq!(reply["result"]["size_control"], enabled, "{reply}");
            if enabled {
                let channel = reply["result"]["channel"].as_u64().unwrap() as u32;
                assert!(conn.stash.is_empty(), "reply must precede stream frames");
                let grid = vec![80, 0, 24, 0, 0];
                assert_eq!(conn.read(Duration::from_secs(5)), Some((channel, wire::SIZE_CONTROL, grid)));
            }
        }
    }
}
