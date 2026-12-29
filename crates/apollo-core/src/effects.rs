//! What a program does to the person's machine rather than to its screen: it rings, notifies, or
//! writes the clipboard. Subscribers that asked are told while it happens, never later: nothing
//! keeps an effect. Core has no clipboard and shows nothing: clients decide who does.

use crate::runtime::{Core, State};
use crate::wire::Conn;
use ghostty_vt::{CLIPBOARD_MAX_BYTES, Effect, PlacedEffect, StatusReport};
use serde_json::{Value, json};
use std::collections::{BTreeSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Told of one terminal in a second. What comes on top is dropped.
const PER_SECOND: usize = ghostty_vt::MAX_EFFECTS;

/// A notification's text in bytes: Ghostty reads at most 2048, and each can become a U+FFFD.
const NOTIFY_MAX: usize = 3 * 2048;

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

    fn lately(&self, now: Instant) -> bool {
        self.0.back().is_some_and(|at| now.duration_since(*at) < Duration::from_secs(1))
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

/// What another core says a program did, if it is one of ours and no bigger than ours get.
pub(crate) fn from_afar(said: &Value) -> Option<Value> {
    let title = said["title"].as_str().unwrap_or_default();
    let effect = match said["kind"].as_str()? {
        "bell" => Effect::Bell,
        "notify" => Effect::Notify { title: title.into(), body: said["body"].as_str()?.into() },
        "clipboard" if said["too_big"] == true => Effect::Clipboard(None),
        "clipboard" => {
            let data = said["data"].as_str().filter(|data| data.len() / 4 * 3 <= CLIPBOARD_MAX_BYTES + 3)?;
            Effect::Clipboard(Some(crate::put::decode(data)?))
        }
        _ => return None,
    };
    let fits = match &effect {
        Effect::Notify { title, body } => title.len() + body.len() <= NOTIFY_MAX,
        Effect::Clipboard(Some(bytes)) => bytes.len() <= CLIPBOARD_MAX_BYTES,
        _ => true,
    };
    fits.then(|| data(effect))
}

impl Core {
    /// What a program said in one read: its status reports, and each effect in its place among them.
    /// Those left are for after its title and progress, which come after all reports.
    pub(crate) fn tell_said(
        &self,
        st: &mut State,
        id: u32,
        reports: &[StatusReport],
        mut effects: Vec<PlacedEffect>,
    ) -> Vec<PlacedEffect> {
        let last = effects.split_off(effects.iter().position(|effect| effect.last).unwrap_or(effects.len()));
        let mut told = 0;
        for effect in effects {
            if effect.after_reports > told {
                self.report_status(st, id, &reports[told..effect.after_reports], None);
                told = effect.after_reports;
            }
            self.tell_effects(st, id, vec![effect]);
        }
        if told < reports.len() {
            self.report_status(st, id, &reports[told..], None);
        }
        last
    }

    pub(crate) fn tell_effects(&self, st: &mut State, id: u32, effects: Vec<PlacedEffect>) {
        for effect in effects {
            let record = json!(crate::terminals::Public(st.reg.terminals[&id].clone()));
            self.tell_effect(st, &crate::terminals::address(id), data(effect.what), &record);
        }
    }

    /// Tells who asked, within the limit: of a terminal here or on a machine.
    pub(crate) fn tell_effect(&self, st: &mut State, address: &str, data: Value, record: &Value) {
        if !st.events.subs.iter().any(|sub| sub.filter.wants_effects(record)) {
            return;
        }
        let now = Instant::now();
        st.effects_told.retain(|_, told| told.lately(now));
        if st.effects_told.entry(address.into()).or_default().another(now) {
            self.effect_event(st, address, data, record);
        }
    }

    /// Asks each machine for the effects clients of this core want from it, and for no others.
    /// Another core that asks gets only our own.
    pub(crate) fn ask_for_effects(&self, st: &State) {
        for m in st.machines.iter() {
            let Some(crate::remote::LineState::Connected(line)) = st.lines.get(&m.id) else { continue };
            let filters = st.events.subs.iter().map(|sub| &sub.filter).filter(|f| f.effects && !f.here_only);
            // None: not only of terminals that were named.
            let named: Option<BTreeSet<&str>> = filters.clone().try_fold(BTreeSet::new(), |mut named, filter| {
                let (machine, terminal) = filter.terminal.as_ref()?.split_once('/').unwrap_or_default();
                if machine == m.name {
                    named.insert(terminal);
                }
                Some(named)
            });
            line.ask_for_effects(match named {
                None => json!({"on": true}),
                Some(named) if named.is_empty() => json!({"on": false}),
                Some(named) => json!({"on": true, "terminals": named}),
            });
        }
    }

    /// The other core changes what its subscription asks for.
    pub(crate) fn effects_wanted(&self, conn: &Arc<Conn>, params: &Value) {
        let mut st = self.lock();
        let mut subs = st.events.subs.iter_mut();
        if let Some(sub) = subs.find(|sub| params["channel"].as_u64().is_some_and(|ch| sub.is(conn, Some(ch as u32)))) {
            sub.filter.effects = params["on"] == true;
            let names = |all: &Vec<Value>| all.iter().filter_map(|t| t.as_str().map(String::from)).collect();
            sub.filter.effects_of = params["terminals"].as_array().map(names);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_another_core_calls_an_effect_is_checked() {
        let good = [
            json!({"kind": "bell"}),
            json!({"kind": "notify", "body": "b"}),
            json!({"kind": "notify", "title": "t", "body": "b"}),
            json!({"kind": "clipboard", "data": "aGk="}),
            json!({"kind": "clipboard", "too_big": true}),
        ];
        for effect in good {
            assert_eq!(from_afar(&effect), Some(effect.clone()));
            let mut more = effect.clone();
            more["terminal"] = json!("t1");
            assert_eq!(from_afar(&more), Some(effect), "and nothing else");
        }
        let long = |n: usize| "A".repeat(n);
        for bad in [
            json!(null),
            json!({"kind": "run"}),
            json!({"kind": "notify"}),
            json!({"kind": "notify", "body": 1}),
            json!({"kind": "notify", "body": long(NOTIFY_MAX + 1)}),
            json!({"kind": "notify", "title": long(NOTIFY_MAX), "body": "b"}),
            json!({"kind": "clipboard"}),
            json!({"kind": "clipboard", "data": "no base64!"}),
            json!({"kind": "clipboard", "data": long(2 << 20)}),
        ] {
            assert_eq!(from_afar(&bad), None, "{}", &bad.to_string()[..20.min(bad.to_string().len())]);
        }
    }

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
