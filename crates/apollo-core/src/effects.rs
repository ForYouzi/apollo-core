//! What a program does to the person's machine rather than to its screen: it rings, notifies, or
//! writes the clipboard. Subscribers that asked are told while it happens, never later: nothing
//! keeps an effect. Core has no clipboard and shows nothing: clients decide who does.

use crate::runtime::{Core, State};
use crate::wire::Conn;
use ghostty_vt::{Effect, PlacedEffect, StatusReport};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Told of one terminal in a second. What comes on top is dropped.
const PER_SECOND: usize = ghostty_vt::MAX_EFFECTS;

/// When the last effects of a terminal were told.
#[derive(Default)]
pub struct Told(VecDeque<Instant>);

impl Told {
    fn another(&mut self, now: Instant) -> bool {
        while self.0.front().is_some_and(|at| now.duration_since(*at) >= Duration::from_secs(1)) {
            self.0.pop_front();
        }
        let room = self.0.len() < PER_SECOND;
        if room {
            self.0.push_back(now);
        }
        room
    }
}

fn data(effect: Effect) -> Value {
    match effect {
        Effect::Bell => json!({"kind": "bell"}),
        Effect::Notify { title, body } if title.is_empty() => json!({"kind": "notify", "body": body}),
        Effect::Notify { title, body } => json!({"kind": "notify", "title": title, "body": body}),
        Effect::Clipboard(Some(bytes)) => json!({"kind": "clipboard", "data": crate::put::encode(&bytes)}),
        Effect::Clipboard(None) => json!({"kind": "clipboard", "too_big": true}),
    }
}

impl Core {
    /// What a program said in one read, in its order: status reports, its title, effects.
    pub(crate) fn tell_said(
        &self,
        st: &mut State,
        id: u32,
        reports: &[StatusReport],
        effects: Vec<PlacedEffect>,
        title: &mut Option<String>,
    ) {
        let mut told = 0;
        for PlacedEffect { what, after_reports, after_title } in effects {
            if after_reports > told {
                self.report_status(st, id, &reports[told..after_reports], None);
                told = after_reports;
            }
            if after_title && let Some(title) = title.take() {
                self.tell_title(st, id, title);
            }
            let asked = st.events.subs.iter().any(|sub| sub.filter.effects);
            if asked && st.effects_told.entry(id).or_default().another(Instant::now()) {
                let record = json!(crate::terminals::Public(st.reg.terminals[&id].clone()));
                self.effect_event(st, &crate::terminals::address(id), data(what), &record);
            }
        }
        if told < reports.len() {
            self.report_status(st, id, &reports[told..], None);
        }
    }

    /// Whether a client of this core asks for effects, also those of machines. Another core that
    /// asks gets our own only.
    pub(crate) fn effects_asked(&self, st: &State) -> bool {
        st.events.subs.iter().any(|sub| sub.filter.effects && !sub.filter.here_only)
    }

    /// Machines send effects only while somebody here asks.
    pub(crate) fn ask_for_effects(&self, st: &State) {
        let asked = self.effects_asked(st);
        for state in st.lines.values() {
            if let crate::remote::LineState::Connected(line) = state {
                line.ask_for_effects(asked);
            }
        }
    }

    /// The other core changes what its subscription asks for.
    pub(crate) fn effects_wanted(&self, conn: &Arc<Conn>, params: &Value) {
        let mut st = self.lock();
        let mut subs = st.events.subs.iter_mut();
        if let Some(sub) = subs.find(|sub| params["channel"].as_u64().is_some_and(|ch| sub.is(conn, Some(ch as u32)))) {
            sub.filter.effects = params["on"] == true;
        }
        self.ask_for_effects(&st);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ten_a_second_are_told_whatever_second_that_is() {
        let start = Instant::now();
        let mut told = Told::default();
        // One each 50 ms: twice as many as may go out.
        let at: Vec<u64> =
            (0..100).map(|n| n * 50).filter(|ms| told.another(start + Duration::from_millis(*ms))).collect();
        assert_eq!(at.len(), 50);
        for window in at.windows(PER_SECOND + 1) {
            assert!(window[PER_SECOND] - window[0] >= 1000, "{window:?}");
        }
    }
}
