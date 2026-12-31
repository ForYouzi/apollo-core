//! Viewers: raw attach streams on framed connections. First paint, live
//! bytes (minus answered queries), input, and who sets the size.

use crate::holder_proto as proto;
use crate::relay::image_answer_wait;
use crate::rpc::RpcError;
use crate::runtime::{Core, State};
use crate::wire::{self, Conn};
use ghostty_vt::Rgb;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

mod paint;
#[cfg(test)]
mod tests;
use paint::{ANSI, Now, Paint, REFLOW, SNAPSHOT, paint, paints, with_state};
pub(crate) use paint::{FORMS, IMAGES, Screens, bare_screen};

/// What a viewer's own terminal looks like, reported by the client.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Default, Debug, PartialEq)]
pub struct Display {
    /// Default foreground as `#rrggbb`.
    pub fg: Option<String>,
    /// Default background as `#rrggbb`.
    pub bg: Option<String>,
    /// Cursor color as `#rrggbb`.
    pub cursor: Option<String>,
    /// Cell size in pixels: `[width, height]`.
    pub cell: Option<[u32; 2]>,
    /// Palette colors by index, `"0"` to `"255"`, as `#rrggbb`. Replaces the
    /// palette given before; indexes not in it are core's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub palette: Option<BTreeMap<String, String>>,
    /// Whether the theme is light or dark. Without it, the background decides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appearance: Option<Appearance>,
    /// It shows kitty images, and so answers the program about them. While no
    /// viewer does, core answers; not after `false` from the one that leads or
    /// from `terminal.run`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graphics: Option<bool>,
}

#[derive(Serialize, Deserialize, JsonSchema, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Appearance {
    Light,
    Dark,
}

pub struct Viewer {
    pub conn: Arc<Conn>,
    pub channel: u32,
    /// The terminal here that this viewer runs in, which shows what it receives.
    caller: Option<u32>,
    pub observe: bool,
    /// It applies the terminal's grid, so it hears of every change.
    size_control: bool,
    snapshot: bool,
    leads: bool,
    focused: bool,
    size: (u16, u16),
    display: Display,
    /// What its input is counted under.
    input_id: Option<String>,
    /// An unfinished sequence exceeded continuation tracking; skip its tail.
    pub(crate) recovering: bool,
    /// It shows images and was painted in the middle of an upload: the end of
    /// that upload brings it a new paint.
    missed_upload: bool,
    answers: crate::relay::Answers,
}

#[derive(Deserialize)]
pub(crate) struct Facts {
    #[serde(flatten)]
    display: Display,
    pub size: Option<proto::Size>,
}

impl Viewer {
    fn form(&self) -> usize {
        let form = match (self.snapshot, self.size_control) {
            (true, _) => SNAPSHOT,
            (_, true) => REFLOW,
            _ => ANSI,
        };
        if self.shows_images() { form + IMAGES } else { form }
    }

    fn shows_images(&self) -> bool {
        self.display.graphics == Some(true)
    }

    /// It can see the images that come now, and its answers reach the program.
    fn answers_images(&self) -> bool {
        self.shows_images() && !self.observe && !self.recovering && !self.missed_upload
    }

    fn size_notice(&self, cols: u16, rows: u16) -> [u8; 5] {
        let [c0, c1] = cols.to_le_bytes();
        let [r0, r1] = rows.to_le_bytes();
        [c0, c1, r0, r1, u8::from(self.leads)]
    }

    /// The screen as it is now, after what is queued or in place of it.
    fn repaint(&mut self, out: &mut wire::Outbox, now: &Now) {
        // A snapshot has the history too: nothing queued is still needed. Bytes
        // follow what is queued, and count: many reads must not pile them up.
        let follows = |out: &mut wire::Outbox, paint: &Paint| out.data(self.channel, &paint.bytes);
        if self.snapshot || !now.paints[self.form()].as_ref().is_some_and(|paint| follows(out, paint)) {
            self.recover(out, now);
        }
        self.painted(now);
    }

    fn painted(&mut self, now: &Now) {
        self.recovering = now.recovering;
        self.missed_upload = now.uploading && self.shows_images();
    }

    /// A paint in place of what is queued, and of the images in it.
    fn recover(&mut self, out: &mut wire::Outbox, now: &Now) {
        let (cols, rows) = now.grid;
        let size = self.size_control.then(|| self.size_notice(cols, rows).to_vec());
        out.drop_backlog(self.channel, size);
        self.answers.forget_after(out.position(self.channel).0);
        let paint = now.paints[self.form()].as_ref();
        if let Some(paint) = paint {
            paint.queue(out, self.channel);
        }
        self.painted(now);
    }
}

impl Display {
    /// Answer the program's color and cell-size queries with these facts.
    pub(crate) fn apply(&self, screen: &mut ghostty_vt::Terminal) {
        let palette: Vec<_> = self
            .palette
            .iter()
            .flatten()
            .filter_map(|(index, color)| index.parse().ok().zip(rgb(Some(color))))
            .collect();
        let dark = self.appearance.map(|a| a == Appearance::Dark);
        let color = |hex: &Option<String>| rgb(hex.as_deref());
        screen.set_display(color(&self.fg), color(&self.bg), color(&self.cursor), &palette, dark);
        if let Some(cell) = self.cell {
            screen.set_cell_size(cell.into());
        }
    }
}

fn rgb(hex: Option<&str>) -> Option<Rgb> {
    let hex = hex?.strip_prefix('#')?;
    let n = u32::from_str_radix(hex, 16).ok().filter(|_| hex.len() == 6)?;
    Some([(n >> 16) as u8, (n >> 8) as u8, n as u8])
}

pub struct AttachRequest {
    pub caller: Option<u32>,
    pub observe: bool,
    pub size_control: bool,
    /// It decodes our snapshots: paint with them.
    pub snapshot: bool,
    pub history: usize,
    pub size: (u16, u16),
    pub display: Display,
    pub resumed: bool,
    pub input_id: Option<String>,
}

/// How many `input_id`s a terminal remembers, beside those of attached viewers.
const MAX_TYPED: usize = 64;

/// Refuses to show `id` in `caller` if `id` already shows `caller`, itself or through others.
fn refuse_loop(st: &State, id: u32, caller: u32) -> Result<(), RpcError> {
    let mut showing = vec![caller];
    let mut next = 0;
    while let Some(&t) = showing.get(next) {
        next += 1;
        for by in st.viewers.get(&t).into_iter().flatten().filter_map(|v| v.caller) {
            if !showing.contains(&by) {
                showing.push(by);
            }
        }
    }
    if !showing.contains(&id) {
        return Ok(());
    }
    let called = st.called(id);
    let message = if id == caller {
        format!("{called} is the terminal you are in: attached to itself, it would show its own output forever")
    } else {
        format!(
            "{called} already shows the terminal you are in: attached to each other, they would repeat their output forever"
        )
    };
    Err(RpcError::new("refused", message, "attach from another terminal"))
}

impl Core {
    /// Adds a viewer: queues the first paint, then every live byte follows in order. Also how much
    /// the program got of what it typed before, if it is counted.
    pub fn attach(&self, conn: &Arc<Conn>, id: u32, req: AttachRequest) -> Result<(u32, Option<u64>), RpcError> {
        let mut st = self.lock();
        // It ended before this call ran: nothing would ever take the viewer away.
        if conn.gone.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(RpcError::new("unavailable", "the connection has ended", ""));
        }
        if let Some(caller) = req.caller {
            refuse_loop(&st, id, caller)?;
        }
        if let Some(t) = st.reg.terminals.get(&id) {
            t.check_program()?;
        }
        if !st.screens.contains_key(&id) {
            return Err(RpcError::new(
                "finished",
                format!("{} has finished", st.called(id)),
                format!("read what it left: apc read {}", crate::terminals::address(id)),
            ));
        }
        // Its count is final only once nothing can come from its older stream any more.
        let received = req.input_id.as_ref().map(|input| {
            let older = |v: &Viewer| v.input_id.as_ref() == Some(input);
            for v in st.viewers.get(&id).into_iter().flatten().filter(|v| older(v)) {
                v.conn.with(|out| out.close(v.channel, b""));
            }
            self.drop_viewers(&mut st, older, Some(id));
            let State { reg, viewers, .. } = &mut *st;
            let typed = &mut reg.terminals.get_mut(&id).expect("has a screen").typed;
            let attached =
                |of: &String| viewers.get(&id).into_iter().flatten().any(|v| v.input_id.as_ref() == Some(of));
            let at = typed.iter().position(|(of, _)| of == input);
            let last = at.map_or_else(|| (input.clone(), 0), |at| typed.remove(at));
            if typed.len() >= MAX_TYPED
                && let Some(oldest) = typed.iter().position(|(of, _)| !attached(of))
            {
                typed.remove(oldest);
            }
            typed.push(last);
            // What waits for an agent's input to end is on its way too.
            typed.last().expect("just added").1 + st.gates.get(&id).map_or(0, |gate| gate.held_for(input))
        });
        let channel = conn.new_channel();
        let recovering = st.screens[&id].continuation().is_none();
        // After a crash or a lost line anybody can come back first, so then only the size tells who led.
        let others = |of: fn(&Viewer) -> bool| st.viewers.get(&id).is_some_and(|vs| vs.iter().any(of));
        let t = &st.reg.terminals[&id];
        let free = !t.sized || (t.vacant && !others(|v| !v.observe));
        let claim = !req.observe
            && (!req.resumed
                || (!others(|v| v.leads)
                    && ((free && req.size.0 > 0 && req.size.1 > 0) || req.size == st.screens[&id].size())));
        let viewers = st.viewers.entry(id).or_default();
        let index = viewers.len();
        viewers.push(Viewer {
            conn: conn.clone(),
            channel,
            caller: req.caller,
            observe: req.observe,
            size_control: req.size_control,
            snapshot: req.snapshot,
            leads: false,
            focused: false,
            size: req.size,
            display: req.display,
            input_id: req.input_id,
            recovering,
            missed_upload: false,
            answers: crate::relay::Answers::of_returning_viewer(req.resumed),
        });
        if claim {
            self.apply_size(&mut st, id, index);
        }
        let form = st.viewers[&id][index].form();
        let paint = paint(&st, id, req.history, form);
        let t = &st.reg.terminals[&id];
        let (cols, rows) = (t.cols, t.rows);
        let uploading = st.relays.get(&id).is_some_and(|r| r.uploading);
        let v = st.viewers.get_mut(&id).unwrap().last_mut().unwrap();
        v.recovering |= paint.is_none();
        v.missed_upload = uploading && v.shows_images();
        conn.with(|out| {
            out.open_paused(channel);
            if v.input_id.is_some() {
                out.confirm_input(channel);
            }
            if v.size_control {
                out.size_marker(channel, &v.size_notice(cols, rows));
            }
            if let Some(paint) = &paint {
                paint.queue(out, channel);
            }
        });
        Ok((channel, received))
    }

    /// A single runtime task owns image deadlines, including output from holder threads.
    pub async fn expire_image_answers(self: Arc<Self>) {
        loop {
            let next = {
                let mut st = self.lock();
                let now = tokio::time::Instant::now();
                let due: Vec<_> = st
                    .image_deadlines
                    .iter()
                    .filter(|(_, (_, at))| *at <= now)
                    .map(|(&id, &(wait, _))| (id, wait))
                    .collect();
                for (id, wait) in due {
                    st.image_deadlines.remove(&id);
                    let Some(relay) = st.relays.get_mut(&id) else { continue };
                    let late = relay.expire(wait);
                    if let Some(wait) = relay.take_wait() {
                        st.image_deadlines.insert(id, (wait, now + image_answer_wait()));
                    }
                    let Some(gate) = st.gates.get_mut(&id) else { continue };
                    let late = gate.reply(&late);
                    if let Some(link) = st.link(id) {
                        link.input(id, &late);
                    }
                }
                st.image_deadlines.values().map(|&(_, at)| at).min()
            };
            match next {
                Some(at) => tokio::select! {
                    _ = tokio::time::sleep_until(at) => {}
                    _ = self.image_due.notified() => {}
                },
                None => self.image_due.notified().await,
            }
        }
    }

    /// Gives every viewer the screen as it is now, then `after`.
    pub(crate) fn repaint(&self, st: &mut State, id: u32, after: &[u8]) {
        let mut now = paints(st, id, st.viewers.get(&id).into_iter().flatten());
        now.paints.iter_mut().flatten().for_each(|paint| paint.bytes.extend(after));
        for v in st.viewers.get_mut(&id).into_iter().flatten() {
            v.conn.clone().with(|out| v.repaint(out, &now));
        }
        self.settle_images(st, id);
    }

    /// Core answers the images that no viewer will.
    fn settle_images(&self, st: &mut State, id: u32) {
        let State { relays, viewers, gates, .. } = st;
        let Some(relay) = relays.get_mut(&id) else { return };
        let answers = settled(relay, viewers.get(&id));
        if !answers.is_empty() {
            let answers = gates.entry(id).or_default().reply(&answers);
            if let Some(link) = st.link(id) {
                link.input(id, &answers);
            }
        }
    }

    /// Program output: through the relay to the screen and every viewer,
    /// then whatever status, progress or title it reported.
    pub fn output(self: &Arc<Self>, st: &mut State, id: u32, bytes: &[u8]) {
        self.resume_output(st, id, bytes, crate::runtime::now_ms());
        st.last_output.insert(id, Instant::now());
        *st.output_seq.entry(id).or_default() += 1;
        let mut terminal = st.reg.terminals.get_mut(&id);
        if let Some(t) = &mut terminal {
            t.printed += bytes.iter().filter(|b| **b == b'\n').count() as u64;
        }
        // While a read scrolls the app, its frames are ours alone: viewers get one repaint after.
        let scrolling = st.stitching.contains(&id);
        let instance = terminal.as_ref().and_then(|t| t.holder.as_ref());
        let State { screens, relays, viewers, holders, output_watch, gates, .. } = st;
        let holder = holders.iter().find(|l| Some(&l.instance) == instance);
        let Some(screen) = screens.get_mut(&id) else { return };
        screen.take_effects(); // of what was replayed into it: those aren't live
        let relay = relays.entry(id).or_default();
        relay.win32_input = terminal.as_ref().is_some_and(|t| t.win32_input);
        relay.no_images = terminal.as_ref().is_some_and(|t| t.images == Some(false));
        relay.received += bytes.len() as u64;
        let viewers_here = viewers.get(&id);
        relay.viewer_answers = !scrolling && viewers_here.into_iter().flatten().any(Viewer::answers_images);
        let (mut recovery_forms, mut then_answers) = ([false; FORMS], false);
        relay.missed = Default::default();
        for viewer in viewers_here.into_iter().flatten().filter(|v| v.recovering || v.missed_upload && !scrolling) {
            let answers = !scrolling && viewer.shows_images() && !viewer.observe;
            if viewer.recovering {
                recovery_forms[viewer.form()] = true;
                then_answers |= answers;
            } else {
                relay.missed.forms[viewer.form()] = true;
                relay.missed.answers |= answers;
            }
        }
        let (out, recovered) = if recovery_forms.contains(&true) {
            relay.feed_to_ground(screen, bytes, recovery_forms, then_answers)
        } else {
            (relay.feed(screen, bytes), None)
        };
        if let Some(watchers) = output_watch.get_mut(&id).filter(|_| !scrolling) {
            watchers.retain(|w| w.send(out.clone()).is_ok());
        }
        let (asked, uploaded) = (relay.take_asked(), relay.uploaded.take());
        let (replies, wait) = relay.take_replies(screen, attached(viewers_here), attached(viewers_here));
        let replies = ordered_replies(gates.entry(id).or_default(), &replies);
        if let Some(link) = holder {
            link.input(id, &replies);
        }
        if let Some(wait) = wait {
            st.image_deadlines.insert(id, (wait, tokio::time::Instant::now() + image_answer_wait()));
            self.image_due.notify_one();
        }
        let reports = screen.take_status_reports();
        let title = screen.take_title_changed().then(|| screen.title());
        let progress = screen.take_progress();
        let mut effects = screen.take_effects();
        // Nobody hears a program ring because a read scrolls it past its end.
        effects.retain(|effect| !scrolling || effect.what != ghostty_vt::Effect::Bell);
        let full_screen = screen.alt_screen();
        // Before any repaint below, so it carries the mode this output just set.
        if let Some(t) = terminal.filter(|t| t.win32_input != relay.win32_input) {
            t.win32_input = relay.win32_input;
            self.save(st);
        }
        if full_screen && let Some(t) = st.reg.terminals.get_mut(&id) {
            t.full_screen = true;
        }
        let last_effects = self.tell_said(st, id, &reports, effects);
        if !reports.is_empty() && crate::foreground::unsure(&st.reg.terminals[&id]) && st.looks.insert(id) {
            let _ = self.jobs.send(crate::notes::Job::Look(id));
        }
        if let Some(progress) = progress {
            self.progress_sent(st, id, progress);
        }
        let painted = |ground: crate::relay::Ground| {
            let mut form = 0..;
            let paint = |screen| form.next().zip(screen).map(|(form, screen)| with_state(st, id, form, screen));
            let paints = ground.screens.map(paint);
            let grid = st.reg.terminals.get(&id).map_or((0, 0), |t| (t.cols, t.rows));
            (ground.at, Now { paints, grid, recovering: false, uploading: ground.uploading })
        };
        let (recovered, uploaded) = (recovered.map(painted), uploaded.map(painted));
        // Sends the bytes up to `to`. False: it falls too far behind.
        let send = |v: &mut Viewer, ob: &mut wire::Outbox, from: usize, to: usize| {
            if !ob.data(v.channel, &out[from..to]) {
                return false;
            }
            let (_, end) = ob.position(v.channel);
            let here = |asked: &&crate::relay::Asked| (asked.at > from || from == 0) && asked.at <= to;
            for asked in asked.iter().filter(here).filter(|_| !v.observe) {
                v.answers.expect(asked, v.answers_images(), end - (to - asked.at) as u64);
            }
            true
        };
        let mut behind = Vec::new();
        for (index, v) in st.viewers.get_mut(&id).into_iter().flatten().enumerate().filter(|_| !scrolling) {
            let ground = recovered.as_ref().and_then(|(at, now)| Some((*at, now, now.paints[v.form()].as_ref()?)));
            if v.recovering && ground.is_none() {
                continue;
            }
            v.conn.clone().with(|ob| {
                let mut from = 0;
                if let Some((at, now, paint)) = ground.filter(|_| v.recovering) {
                    paint.queue(ob, v.channel);
                    v.painted(now);
                    from = at;
                }
                let mut fits = true;
                if let Some((at, now)) = uploaded.as_ref().filter(|_| v.missed_upload) {
                    fits = send(v, ob, from, *at);
                    if fits {
                        v.repaint(ob, now);
                    }
                    from = *at;
                }
                if !fits || !send(v, ob, from, out.len()) {
                    behind.push(index);
                }
            });
        }
        if !behind.is_empty() {
            let now = paints(st, id, behind.iter().map(|&index| &st.viewers[&id][index]));
            let viewers = st.viewers.get_mut(&id).expect("viewers with queued output");
            for index in behind {
                let v = &mut viewers[index];
                v.conn.clone().with(|ob| v.recover(ob, &now));
            }
        }
        self.settle_images(st, id);
        if let Some(title) = title {
            let t = st.reg.terminals.get_mut(&id).expect("live terminal");
            (t.title, t.title_ms) = (title.clone(), crate::runtime::now_ms());
            self.save_soon();
            self.emit(st, "title", id, serde_json::json!({"title": title}));
        }
        self.tell_effects(st, id, last_effects);
    }

    /// Applies 7501 reports, or those of a `source` outside the terminal, and tells
    /// subscribers what changed. False: nothing was allowed to.
    pub fn report_status(
        &self,
        st: &mut State,
        id: u32,
        reports: &[ghostty_vt::StatusReport],
        source: Option<&crate::status::Source>,
    ) -> bool {
        let word = |st: &State| crate::status::state(&st.reg.terminals[&id]).map(String::from);
        let (mut applied, mut said, mut word_changed) = (false, false, false);
        let mut another = crate::foreground::from_another(&st.reg.terminals[&id], source);
        for r in reports {
            let was = word(st);
            if another && r.state == "clear" {
                // Its own reports are what a program takes back, also by a full reset: it has none.
                if source.is_none() {
                    continue;
                }
            } else if std::mem::take(&mut another) {
                let change = crate::status::reset(st.reg.terminals.get_mut(&id).expect("live terminal"));
                self.status_changed(st, id, change);
            }
            let t = st.reg.terminals.get_mut(&id).expect("live terminal");
            let change = match source {
                None => crate::status::apply(t, r),
                Some(source) => match crate::status::apply_from(t, r, source) {
                    Some(change) => change,
                    None => continue,
                },
            };
            applied = true;
            said |= r.state != "clear"; // taking something back tells nothing about who is there now
            self.status_changed(st, id, change);
            word_changed |= word(st) != was;
        }
        if said {
            crate::foreground::whose_is_open(st.reg.terminals.get_mut(&id).expect("live terminal"));
        }
        // Losing the holder too (a reboot) leaves no tail to replay: queue a new word,
        // and with it a turn or news, for immediate persistence. Messages and progress can wait.
        if word_changed {
            self.save(st)
        } else {
            self.save_soon()
        }
        applied
    }

    pub fn status_changed(&self, st: &mut State, id: u32, change: crate::status::Change) {
        let t = st.reg.terminals.get_mut(&id).expect("reported terminal");
        let first_task_finished = t.first_task_turn.is_some_and(|turn| {
            t.turn > turn
                || change.stuck
                || (change.root_report
                    && t.status.as_ref().is_some_and(|s| matches!(s.state.as_str(), "done" | "blocked" | "error")))
        });
        if first_task_finished {
            t.first_task_turn = None;
        }
        let word = crate::status::state(t).map(String::from);
        let (status, records, turn, reported, status_ms, status_by) =
            (t.status.clone(), t.records.clone(), t.turn, t.reported, t.status_ms, t.status_by.clone());
        if change.status {
            self.emit(
                st,
                "status",
                id,
                serde_json::json!({"status": status, "records": records, "reported": reported, "status_ms": status_ms, "status_by": status_by}),
            );
        }
        if change.suspended {
            let suspended = st.reg.terminals[&id].suspended;
            self.emit(st, "suspended", id, serde_json::json!({"suspended": suspended}));
        }
        if change.turn_ended {
            self.emit(st, "turn", id, serde_json::json!({"turn": turn, "state": word}));
        }
        if (change.turn_ended || change.stuck || first_task_finished) && st.reg.terminals[&id].is_live() {
            self.news(st, id);
        }
    }

    fn viewer<'a>(st: &'a mut State, conn: &Arc<Conn>, channel: u32) -> Option<(u32, usize, &'a mut Viewer)> {
        st.viewers.iter_mut().find_map(|(&id, vs)| {
            vs.iter_mut()
                .enumerate()
                .find(|(_, v)| Arc::ptr_eq(&v.conn, conn) && v.channel == channel)
                .map(|(index, v)| (id, index, v))
        })
    }

    /// Typing, resizing or focusing makes a viewer the one whose size and colors count.
    fn touch(&self, st: &mut State, conn: &Arc<Conn>, channel: u32, f: impl FnOnce(&mut Viewer)) -> Option<u32> {
        let (id, index, v) = Self::viewer(st, conn, channel)?;
        if v.observe {
            return None;
        }
        f(v);
        self.apply_size(st, id, index);
        Some(id)
    }

    /// False: it went nowhere, its holder is gone.
    pub fn viewer_input(&self, conn: &Arc<Conn>, channel: u32, bytes: &[u8], automatic: bool) -> bool {
        let mut st = self.lock();
        if *self.leaving.borrow() {
            return false; // the count is written down: the next core gets it
        }
        let Some((id, index, viewer)) = Self::viewer(&mut st, conn, channel) else { return false };
        let of = crate::runtime::Receipt {
            input: viewer.input_id.clone(),
            bytes: bytes.len() as u64,
            conn: Arc::downgrade(conn),
            channel,
        };
        if viewer.observe || bytes.is_empty() {
            of.confirm(); // nobody gets it
            return true;
        }
        let mut of = if automatic { Vec::new() } else { vec![of] };
        let (sent, _) = conn.outbox().position(channel);
        let (bytes, answered) = viewer.answers.input(bytes, automatic, sent);
        if !automatic {
            self.apply_size(&mut st, id, index);
        }
        let State { relays, viewers, gates, .. } = &mut *st;
        let relay = relays.entry(id).or_default();
        let gate = gates.entry(id).or_default();
        // Through the gate, so that nothing overtakes what waits there.
        let (mut now, mut from) = (Vec::new(), 0);
        let pass = |gate: &mut crate::input::Gate, bytes: &[u8]| match bytes {
            [] => Vec::new(),
            _ => gate.viewer_from(bytes, !automatic, Some((conn, channel))),
        };
        for (end, query) in answered {
            let part = &bytes[from..end];
            // Without its start, it went to the program as it came.
            let start = part.windows(3).rposition(|w| w == b"\x1b_G").unwrap_or(part.len());
            now.extend(pass(gate, &part[..start]));
            relay.answer(query, part[start..].to_vec());
            now.extend(gate.reply(&settled(relay, viewers.get(&id))));
            from = end;
        }
        now.extend(pass(gate, &bytes[from..]));
        // One that didn't count can still show that the viewer won't answer those before it.
        now.extend(gate.reply(&settled(relay, viewers.get(&id))));
        gate.holds(&mut of);
        st.pass_on(id, &now, of)
    }

    pub fn viewer_resize(&self, conn: &Arc<Conn>, channel: u32, cols: u16, rows: u16) {
        if cols > 0 && rows > 0 {
            self.touch(&mut self.lock(), conn, channel, |v| v.size = (cols, rows));
        }
    }

    pub(crate) fn viewer_facts(&self, conn: &Arc<Conn>, channel: u32, facts: Facts) {
        let mut st = self.lock();
        let Some((id, index, v)) = Self::viewer(&mut st, conn, channel) else { return };
        let Facts { display, size } = facts;
        v.display.fg = display.fg.or(v.display.fg.take());
        v.display.bg = display.bg.or(v.display.bg.take());
        v.display.cursor = display.cursor.or(v.display.cursor.take());
        v.display.cell = display.cell.or(v.display.cell);
        v.display.palette = display.palette.or(v.display.palette.take());
        v.display.appearance = display.appearance.or(v.display.appearance);
        let showed_images = v.shows_images();
        v.display.graphics = display.graphics.or(v.display.graphics);
        let shows_images_now = !showed_images && v.shows_images();
        if let Some(size) = size.filter(|s| s.cols > 0 && s.rows > 0) {
            v.size = (size.cols, size.rows);
        }
        let leads = v.leads;
        if leads {
            self.apply_size(&mut st, id, index);
        } else if display.graphics.is_some() {
            self.answer_display_change(&mut st, id, false);
        }
        // It has seen none of the images so far.
        if shows_images_now {
            let v = &st.viewers[&id][index];
            let now = paints(&st, id, std::iter::once(v));
            let v = &mut st.viewers.get_mut(&id).expect("this viewer")[index];
            v.conn.clone().with(|out| v.recover(out, &now));
            self.settle_images(&mut st, id);
        }
    }

    /// Focus changes count as activity, and reach programs that asked for them. A program has the
    /// focus while any viewer has it.
    pub fn viewer_focus(&self, conn: &Arc<Conn>, channel: u32, focused: bool) {
        let mut st = self.lock();
        let id = if focused {
            self.touch(&mut st, conn, channel, |v| v.focused = true)
        } else {
            Self::viewer(&mut st, conn, channel).filter(|(_, _, v)| !v.observe).map(|(id, _, v)| {
                v.focused = false;
                id
            })
        };
        if let Some(id) = id
            && (focused || !st.viewers[&id].iter().any(|v| v.focused))
            && st.screens.get(&id).is_some_and(|s| s.dec_mode(1004))
            && let Some(link) = st.link(id)
        {
            link.input(id, if focused { b"\x1b[I" } else { b"\x1b[O" });
        }
    }

    /// A viewer left (`channel` = None: the whole connection went away).
    pub fn detach(&self, conn: &Arc<Conn>, channel: Option<u32>) {
        let mut st = self.lock();
        self.unsubscribe(&mut st, conn, channel);
        let theirs = |v: &Viewer| Arc::ptr_eq(&v.conn, conn) && channel.is_none_or(|c| c == v.channel);
        // A line from another core comes back, a program here that ended does not, unless this core ends it.
        let ended = !conn.network && conn.peer_id.get().is_none() && !*self.leaving.borrow();
        if channel.is_some() || ended {
            let State { viewers, reg, .. } = &mut *st;
            for (id, _) in viewers.iter().filter(|(_, vs)| vs.iter().any(|v| v.leads && theirs(v))) {
                if let Some(t) = reg.terminals.get_mut(id) {
                    t.vacant = true;
                    self.save_soon();
                }
            }
        }
        self.drop_viewers(&mut st, theirs, None);
    }

    /// Those that `leave`, of one terminal or of all.
    fn drop_viewers(&self, st: &mut State, leave: impl Fn(&Viewer) -> bool, of: Option<u32>) {
        let mut touched = Vec::new();
        for (id, vs) in st.viewers.iter_mut().filter(|(id, _)| of.is_none_or(|of| of == **id)) {
            let mut answering_left = false;
            vs.retain(|v| {
                let leaves = leave(v);
                answering_left |= leaves && !v.observe;
                !leaves
            });
            if answering_left {
                touched.push(*id);
            }
        }
        st.viewers.retain(|_, vs| !vs.is_empty());
        for id in touched {
            self.answer_display_change(st, id, false);
        }
    }

    /// Apply the claiming viewer's grid and display facts.
    fn apply_size(&self, st: &mut State, id: u32, leader: usize) {
        let Some(screen) = st.screens.get_mut(&id) else { return };
        let viewers = st.viewers.get_mut(&id).expect("claiming viewer is attached");
        let (cols, rows) = viewers[leader].size;
        // Invalid requested dimensions must not change the actual grid.
        let valid_size = cols > 0 && rows > 0;
        let (cols, rows) = if valid_size { (cols, rows) } else { screen.size() };
        let resized = screen.size() != (cols, rows);
        let old_cell = screen.cell_size();
        viewers[leader].display.apply(screen);
        let (cell, images) = (viewers[leader].display.cell, viewers[leader].display.graphics);
        let cell_changed = old_cell != screen.cell_size();
        let dark = screen.dark();
        if resized {
            screen.resize(cols, rows);
        }
        let report_geometry = resized || cell_changed || st.relays.entry(id).or_default().geometry_owed;
        for (i, v) in viewers.iter_mut().enumerate() {
            let leads = leader == i;
            let changed = v.leads != leads;
            v.leads = leads;
            if v.size_control && (resized || changed) {
                v.conn.with(|out| out.size_marker(v.channel, &v.size_notice(cols, rows)));
            }
        }
        let rec = st.reg.terminals.get_mut(&id).expect("live terminal");
        rec.vacant = false;
        let first_size = valid_size && !rec.sized;
        if valid_size {
            rec.sized = true;
        }
        let cell = cell.or(rec.cell);
        let pixels_changed = cell != rec.cell && !crate::platform::CONPTY;
        rec.cell = cell;
        let images = images.or(rec.images);
        let images_changed = std::mem::replace(&mut rec.images, images) != images;
        if rec.dark.replace(dark) != Some(dark) || pixels_changed || images_changed {
            self.save_soon();
        }
        if resized || pixels_changed {
            let grid = st.reg.terminals[&id].grid(cols, rows);
            if let Some(link) = st.link(id) {
                link.send(&proto::json_frame(proto::RESIZE, id, &grid));
            }
        }
        if resized {
            let rec = st.reg.terminals.get_mut(&id).expect("live terminal");
            rec.cols = cols;
            rec.rows = rows;
            if !first_size {
                self.save_soon();
            }
            self.emit(st, "size", id, serde_json::json!({"cols": cols, "rows": rows}));
        }
        if first_size {
            self.save(st);
        }
        self.answer_display_change(st, id, report_geometry);
    }

    /// The program ended: nothing later brings the paint that a viewer still waits
    /// for, at the end of an unfinished sequence or of a read that scrolls.
    pub(crate) fn queue_last_paints(&self, st: &mut State, id: u32) {
        if let Some(screen) = st.screens.get_mut(&id).filter(|s| s.continuation().is_none()) {
            screen.write(b"\x18");
        }
        let held_back = st.stitching.contains(&id);
        let waits = |v: &&Viewer| held_back || v.recovering;
        let now = paints(st, id, st.viewers.get(&id).into_iter().flatten().filter(waits));
        for v in st.viewers.get_mut(&id).into_iter().flatten().filter(|v| waits(&&**v)) {
            v.conn.clone().with(|out| v.repaint(out, &now));
        }
    }

    fn answer_display_change(&self, st: &mut State, id: u32, report_geometry: bool) {
        let attached = attached(st.viewers.get(&id));
        self.settle_images(st, id);
        let State { screens, relays, gates, .. } = st;
        let Some(screen) = screens.get_mut(&id) else { return };
        let relay = relays.entry(id).or_default();
        let gate = gates.entry(id).or_default();
        // Display changes can notify an idle program, even without a resize or output.
        // In order behind a viewer's image answer; only output begins a wait.
        let (mut replies, _) = relay.take_replies(screen, attached, false);
        if report_geometry && screen.dec_mode(2048) {
            relay.geometry_owed = false;
            let (cols, rows) = screen.size();
            let (width, height) = screen.cell_size();
            let width = width.saturating_mul(cols.into());
            let height = height.saturating_mul(rows.into());
            replies.extend(format!("\x1b[48;{rows};{cols};{height};{width}t").as_bytes());
        }
        let replies = ordered_replies(gate, &replies);
        if let Some(link) = st.link(id) {
            link.input(id, &replies);
        }
    }
}

/// What the program can have, with core's answers to the images that no viewer will answer.
fn settled(relay: &mut crate::relay::Relay, viewers: Option<&Vec<Viewer>>) -> Vec<u8> {
    let answers = |v: &Viewer, number| v.shows_images() && !v.observe && v.answers.expects(number);
    relay.give_up(|number| viewers.into_iter().flatten().any(|v| answers(v, number)))
}

/// Keeps replies that programs read in order behind those that the gate holds.
fn ordered_replies(gate: &mut crate::input::Gate, replies: &[u8]) -> Vec<u8> {
    let mut now = Vec::with_capacity(replies.len());
    let mut i = 0;
    while i < replies.len() {
        let waits = if gate.has_queued_reply() { crate::relay::waiting_reply_len } else { crate::relay::da1_len };
        if let Some(n) = waits(&replies[i..]) {
            now.extend(gate.reply(&replies[i..i + n]));
            i += n;
        } else {
            now.push(replies[i]);
            i += 1;
        }
    }
    now
}

/// Whether a viewer could answer the program: observers' replies never reach it.
fn attached(viewers: Option<&Vec<Viewer>>) -> bool {
    viewers.is_some_and(|vs| vs.iter().any(|v| !v.observe))
}
