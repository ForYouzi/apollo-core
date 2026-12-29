use super::*;

#[tokio::test]
async fn provisional_grants_survive_only_successful_or_ambiguous_launches() {
    let root = crate::test_tmp().join(format!("apc-run-grants-{}", crate::platform::random_hex()));
    let paths = crate::paths::Paths {
        socket: root.join("core.sock"),
        holder_socket: root.join("holder.sock"),
        state: root.clone(),
        config: root.join("config.toml"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, crate::api::CoreInfo { id: "here".into(), name: "here".into() }).unwrap();
    let machine: Machine = serde_json::from_value(json!({
        "name": "away", "target": "away", "id": "away", "host": "away", "version": "test"
    }))
    .unwrap();
    // v0.0.1 starts a run at home only for a caller from another machine: an app's gets one too.
    core.lock().machines.push(machine.clone());
    for (caller, sent) in [(Value::Null, json!("here/app")), (json!("t1"), json!("here/t1")), (json!(7), json!(7))] {
        let params = json!({"on": "away", "argv": ["true"], "caller": caller});
        assert_eq!(route(&core, "terminal.run", &params).unwrap().unwrap().1["caller"], sent);
    }
    let failed = || Err(RpcError::new("spawn_failed", "bad program", "").with("cause", "no_program"));
    let unsure = || failed().map_err(|e: RpcError| e.with("started", "unknown"));
    let stays = || unsure().map_err(|e| e.with("terminal", "t2"));
    let homeless = || RpcError::new("unavailable", "no home folder", "");
    // A core of v0.0.1 sends no more than this.
    let old = |message| {
        let data = json!({"kind": "spawn_failed", "hint": ""});
        Some(Err::<Value, _>(RpcError::from_json(&json!({"code": -32000, "message": message, "data": data}))))
    };
    let exited = old("the holder exited").unwrap().unwrap_err();
    assert!(not_started(&exited, false) && !not_started(&exited, true), "a kept one stays, to be recovered");
    for (first, second, retained) in [
        (Some(failed()), Some(failed()), false),
        (Some(failed()), Some(Ok(json!({}))), true),
        (Some(Ok(json!({}))), Some(failed()), true),
        (Some(failed()), None, true), // The forwarding future was cancelled.
        (Some(failed()), Some(Err(RpcError::new("unavailable", "lost the line", ""))), true),
        (Some(failed()), Some(stays()), true),
        (Some(failed()), Some(unsure()), false), // It isn't kept: ended there, should it still start.
        (Some(failed()), Some(Err(homeless().with("started", "no"))), false),
        (Some(failed()), Some(Err(homeless())), true),
        (Some(failed()), old("cannot start \"x\": No such file or directory"), false),
        (Some(failed()), old("the holder did not answer"), true),
        (Some(failed()), Some(Err(RpcError::new("internal", "cannot save terminals", ""))), true),
    ] {
        let parent = core
            .lock()
            .reg
            .create(crate::terminals::NewTerminal { argv: vec!["true".into()], ..Default::default() }, 0)
            .unwrap();
        let params = json!({"caller": format!("here/{}", crate::terminals::address(parent))});
        let a = RunGrant::start(&core, &machine, "terminal.run", &params).unwrap();
        let b = RunGrant::start(&core, &machine, "terminal.run", &params).unwrap();
        a.answered(&first.unwrap());
        assert!(core.lock().reg.terminals[&parent].afar.contains("away"), "another run still needs the grant");
        match second {
            Some(result) => b.answered(&result),
            None => drop(b),
        }
        assert_eq!(core.lock().reg.terminals[&parent].afar.contains("away"), retained);
        if retained {
            assert!(RunGrant::start(&core, &machine, "terminal.run", &params).is_none());
            assert!(core.lock().reg.terminals[&parent].afar.contains("away"));
        }
        assert!(core.lock().afar_runs.is_empty());
    }
    core.flush_saved().await.unwrap();
    drop(core);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_error_names_only_a_terminal_of_the_machine_it_came_from() {
    let terminal = |given: Value| {
        let e = RpcError::new("spawn_failed", "", "").with("cause", "unknown").with("terminal", given);
        let e = localize_error("box", e);
        assert_eq!(e.more["cause"], "unknown");
        e.more.get("terminal").cloned()
    };
    assert_eq!(terminal(json!("t7")), Some(json!("box/t7")));
    for foreign in [json!("other/t7"), json!("here/t1"), json!("x"), json!(7)] {
        assert_eq!(terminal(foreign), None);
    }
}
