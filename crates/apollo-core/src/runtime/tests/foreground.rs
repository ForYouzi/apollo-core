//! What core makes of what a holder says is in front.

use super::*;

#[tokio::test]
async fn an_answer_about_the_foreground_goes_to_the_request_it_answers() {
    let (core, root) = test_core();
    let (id, frames) = held_terminal(&core, 1);
    let front = |pgid| proto::Foreground { pgid, members: vec![] };
    // The first asker gave up; its answer is still on its way.
    let gave_up = tokio::time::timeout(Duration::from_millis(10), core.in_front(id)).await;
    assert!(gave_up.is_err());
    assert_eq!(frames.try_iter().count(), 1);
    let ask = tokio::spawn({
        let core = core.clone();
        async move { core.in_front(id).await.pgid }
    });
    while frames.try_iter().count() == 0 {
        tokio::task::yield_now().await;
    }
    core.lock().foreground_is(id, front(5));
    core.lock().foreground_is(id, front(7));
    assert_eq!(ask.await.unwrap(), 7);
    drop(core);
    remove_root(&root);
}

/// A live terminal whose holder's frames the test reads.
pub(super) fn held_terminal(core: &Core, pid: u32) -> (u32, mpsc::Receiver<Vec<u8>>) {
    let mut st = core.lock();
    let new = crate::terminals::NewTerminal { argv: vec!["sh".into()], ..Default::default() };
    let id = st.reg.create(new, now_ms()).unwrap();
    let t = st.reg.terminals.get_mut(&id).unwrap();
    (t.holder, t.pid) = (Some("fake".into()), Some(pid));
    let (link, frames) = Link::fake("fake");
    st.holders.push(link);
    (id, frames)
}

/// A stopped process in a group of its own in this session, which its parent does not lead.
#[cfg(unix)]
struct Stopped(std::process::Child);

#[cfg(unix)]
impl Stopped {
    fn new() -> Stopped {
        use std::os::unix::process::CommandExt;
        let child = std::process::Command::new("sleep").arg("100").process_group(0).spawn().unwrap();
        let stopped = Stopped(child);
        unsafe { libc::kill(stopped.0.id() as i32, libc::SIGSTOP) };
        let since = Instant::now();
        while !crate::platform::job_members(stopped.session(), stopped.0.id() as i32).iter().any(|m| m.stopped) {
            assert!(since.elapsed() < Duration::from_secs(10), "it never stopped");
            std::thread::sleep(Duration::from_millis(5));
        }
        stopped
    }

    fn session(&self) -> u32 {
        unsafe { libc::getsid(0) as u32 }
    }
}

#[cfg(unix)]
impl Drop for Stopped {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_group_number_used_again_is_not_the_suspended_job_in_front_again() {
    for (start_known, stays) in [(true, true), (false, false)] {
        let process = Stopped::new();
        let group = process.0.id() as i32;
        let (core, root) = test_core();
        let (id, frames) = held_terminal(&core, process.session());
        {
            let mut st = core.lock();
            let t = st.reg.terminals.get_mut(&id).unwrap();
            suspend(t, group);
            if !start_known {
                t.job.as_mut().unwrap().stopped[0].1 = Some(1);
            }
        }
        let look = tokio::spawn({
            let core = core.clone();
            async move { core.look_in_front(id).await }
        });
        while !look.is_finished() {
            for _ in frames.try_iter() {
                core.lock().foreground_is(id, proto::Foreground { pgid: group, members: vec![] });
            }
            tokio::task::yield_now().await;
        }
        let t = core.lock().reg.terminals[&id].clone();
        assert!(!t.suspended);
        assert_eq!(t.status.is_some(), stays, "start known: {start_known}");
        drop(core);
        remove_root(&root);
    }
}

/// `t` works, and its shell holds it suspended in `group`.
#[cfg(unix)]
fn suspend(t: &mut crate::terminals::Terminal, group: i32) {
    t.status = serde_json::from_value(json!({"state": "working"})).unwrap();
    (t.status_by, t.reported, t.suspended) = (Some("terminal".into()), true, true);
    let members = crate::platform::job_members(t.pid.unwrap(), group);
    t.job = Some(crate::foreground::Job { group, stopped: members.into_iter().map(|m| (m.pid, m.started)).collect() });
}

#[cfg(unix)]
#[test]
fn a_replay_after_a_crash_leaves_a_suspended_agents_status_alone() {
    let process = Stopped::new();
    let (core, root) = test_core();
    let (id, _frames) = held_terminal(&core, process.session());
    let mut st = core.lock();
    suspend(st.reg.terminals.get_mut(&id).unwrap(), process.0.id() as i32);
    let mut welcome = crashed_with(id);
    welcome.terminals[0].pid = process.session();
    // It worked, then something in its shell reset the terminal.
    let tail = b"\x1b]7501;state=working\x1b\\\x1bc".to_vec();
    core.adopt(&mut st, &welcome, HashMap::from([(id, tail)]));
    let t = st.reg.terminals[&id].clone();
    drop(st);
    drop(core);
    remove_root(&root);
    assert_eq!((t.status.map(|s| s.state).as_deref(), t.suspended, t.turn), (Some("working"), true, 0));
}

#[cfg(unix)]
#[tokio::test]
async fn what_the_next_agent_reports_while_core_looks_is_not_cleared_with_the_one_before() {
    use std::io::{BufRead, Write};
    use std::os::unix::process::CommandExt;
    let mut over = std::process::Command::new("true").process_group(0).spawn().unwrap();
    over.wait().unwrap();
    let first = over.id() as i32;
    let mut shell = std::process::Command::new("sh")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    shell.stdin.as_mut().unwrap().write_all(b"sleep 100 & echo $!\n").unwrap();
    let mut second = String::new();
    std::io::BufReader::new(shell.stdout.as_mut().unwrap()).read_line(&mut second).unwrap();
    let second: i32 = second.trim().parse().unwrap();

    let mut after = vec![];
    // Its first reports, or a late one of the hook before: too old to count, or it only clears a child.
    let (busy, idle) = (["working:app=first", "blocked:id=sub"], ["idle:app=first"]);
    let cases: [(&[&str], &[&str], Option<u64>); 5] = [
        (&busy, &["working:app=second"], None),
        (&idle, &["working:app=second"], None),
        (&idle, &["working:app=second", "done:app=second"], None),
        (&busy, &["working:app=first"], Some(1)),
        (&busy, &["clear:id=sub"], Some(9)),
    ];
    for (before, said, seq) in cases {
        let (core, root) = test_core();
        let (id, frames) = held_terminal(&core, shell.id());
        let hook = |seq| crate::status::Source { name: Some("hook".into()), seq: Some(seq), weak: false };
        let reports = |said: &[&str]| {
            let mut parser = ghostty_vt::Terminal::new(1, 1, 0);
            for said in said {
                parser.write(format!("\x1b]7501;state={said}\x1b\\").as_bytes());
            }
            parser.take_status_reports()
        };
        {
            let mut st = core.lock();
            for (seq, said) in before.iter().enumerate() {
                assert!(core.report_status(&mut st, id, &reports(&[*said]), Some(&hook(seq as u64 + 2))));
            }
            let t = st.reg.terminals.get_mut(&id).unwrap();
            (t.front, t.status_of) = (Some(first), Some((first, Some(0))));
        }
        let (tx, mut heard) = tokio::sync::mpsc::channel(64);
        let sink = crate::events::Sink::Plain { tx, behind: Default::default() };
        core.subscribe(&mut core.lock(), crate::events::Filter::default(), sink);
        let look = tokio::spawn({
            let core = core.clone();
            async move { core.look_in_front(id).await }
        });
        let mut asked = 0;
        while !look.is_finished() {
            for _ in frames.try_iter() {
                asked += 1;
                let mut st = core.lock();
                if asked == 2 {
                    let applied = core.report_status(&mut st, id, &reports(said), seq.map(hook).as_ref());
                    assert_eq!(applied, seq != Some(1));
                }
                st.foreground_is(id, proto::Foreground { pgid: second, members: vec![] });
            }
            tokio::task::yield_now().await;
        }
        // Who waits for the one before hears that its status is gone, and then the next one's.
        let mut states = vec![];
        while let Ok(line) = heard.try_recv() {
            let event = serde_json::from_str::<Value>(&line).unwrap()["params"].take();
            if event["type"] == "status" {
                states.push(event["data"]["status"]["app"].as_str().map(String::from));
            }
        }
        let mut st = core.lock();
        let t = st.reg.terminals[&id].clone();
        let app = t.status.map(|s| s.app);
        assert!(states.contains(&None) && states.last() == Some(&app), "{states:?}");
        assert_eq!(t.status_of.map(|(group, _)| group), app.as_ref().map(|_| second), "whose it is, for the next look");
        // Nothing is left of the one before: no child, its turn is over, and hooks count from their own start.
        let next = core.report_status(&mut st, id, &reports(&["working:id=new"]), Some(&hook(1)));
        after.push((asked, app, t.records.len(), t.turn, next));
        drop(st);
        drop(core);
        remove_root(&root);
    }
    unsafe { libc::kill(second, libc::SIGKILL) };
    let _ = (shell.kill(), shell.wait());
    let second = || Some("second".into());
    let turns = [(second(), 1), (second(), 0), (second(), 1), (None, 1), (None, 1)];
    assert_eq!(after, turns.map(|(app, turn)| (2, app, 0, turn, true)));
}
