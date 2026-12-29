//! How far a program says it is (OSC 9;4). It is not its status, and core draws no conclusion from it.

use crate::runtime::{Core, State};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

/// Between two events of a terminal: at most five a second.
const GAP: Duration = Duration::from_millis(200);

#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug, PartialEq)]
pub struct Progress {
    /// normal, error, indeterminate, paused, or none: the program took its progress away.
    pub state: String,
    /// 0..100, for normal, error and paused, when the program said so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<u8>,
    /// What it sent after `9;` (`4;1;40`), at most 32 plain characters.
    pub raw: String,
}

impl Progress {
    /// `None`: the program sent nothing, its terminal was reset.
    pub(crate) fn sent(p: ghostty_vt::Progress) -> Option<Progress> {
        let ghostty_vt::Progress { state, percent, raw } = p;
        (!raw.is_empty()).then(|| Progress { state: state.into(), percent, raw })
    }
}

/// The record's `progress` after an event with `data`: nothing was sent, so there is none.
pub(crate) fn told(data: &serde_json::Value) -> serde_json::Value {
    if data["raw"] == "" { serde_json::Value::Null } else { data.clone() }
}

/// A terminal's last event, kept until the next one may go out.
pub struct Told {
    next: Instant,
    /// The record changed since, maybe back to what the event said: who read it in between must hear.
    changed: bool,
}

impl Core {
    /// A program in terminal `id` sent this.
    pub(crate) fn progress_sent(&self, st: &mut State, id: u32, progress: ghostty_vt::Progress) {
        st.progress_sent.entry(id).or_default().0 += 1;
        self.set_progress(st, id, Progress::sent(progress));
    }

    /// The record has it at once; its event waits while the last one is too recent.
    pub(crate) fn set_progress(&self, st: &mut State, id: u32, progress: Option<Progress>) {
        let Some(t) = st.reg.terminals.get_mut(&id).filter(|t| t.progress != progress) else { return };
        t.progress = progress;
        if let Some(told) = st.progress_told.get_mut(&id) {
            told.changed = true;
        } else {
            self.tell_progress(st, id);
            self.progress_due.notify_one();
        }
    }

    fn tell_progress(&self, st: &mut State, id: u32) {
        let progress = st.reg.terminals[&id].progress.clone();
        let none = || Progress { state: "none".into(), percent: None, raw: String::new() };
        let data = serde_json::json!(progress.unwrap_or_else(none));
        st.progress_told.insert(id, Told { next: Instant::now() + GAP, changed: false });
        self.emit(st, "progress", id, data);
    }

    /// One task for all terminals: what changed since a terminal's last event goes out when it may.
    pub async fn tell_progress_when_due(self: Arc<Self>) {
        loop {
            let next = {
                let mut st = self.lock();
                let now = Instant::now();
                let due: Vec<u32> =
                    st.progress_told.iter().filter(|(_, told)| told.next <= now).map(|(id, _)| *id).collect();
                for id in due {
                    let told = st.progress_told.remove(&id).expect("due");
                    if told.changed && st.reg.terminals.contains_key(&id) {
                        self.tell_progress(&mut st, id);
                    }
                }
                st.progress_told.values().map(|told| told.next).min()
            };
            match next {
                Some(at) => tokio::time::sleep_until(at).await,
                None => self.progress_due.notified().await,
            }
        }
    }
}
