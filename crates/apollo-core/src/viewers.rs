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

#[cfg(test)]
mod tests;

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
    /// viewer does, core answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graphics: Option<bool>,
}

#[derive(Serialize, Deserialize, JsonSchema, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Appearance {
    Light,
    Dark,
}

/// How a screen is painted on a viewer: as escape sequences, those with soft
/// wraps kept (for a viewer at the terminal's own grid), or Ghostty's snapshot.
const ANSI: usize = 0;
const REFLOW: usize = 1;
const SNAPSHOT: usize = 2;
/// Added to a form: with the images too.
const IMAGES: usize = 3;
pub(crate) const FORMS: usize = 6;
/// The bare screen in each of these forms, where someone needs it.
pub(crate) type Screens = [Option<Bare>; FORMS];
pub(crate) type Paints = [Option<Paint>; FORMS];

pub(crate) struct Bare {
    pub(crate) screen: Vec<u8>,
    /// Those a snapshot leaves out; escape sequences have them in `screen`.
    images: Vec<u8>,
}

/// What puts the whole screen on a viewer: a snapshot if it takes those, then bytes.
pub(crate) struct Paint {
    snapshot: Vec<u8>,
    bytes: Vec<u8>,
}

impl Paint {
    /// Whatever its size, which the terminal's scrollback setting bounds: it still flows by credit.
    fn queue(&self, out: &mut wire::Outbox, channel: u32) {
        out.paint(channel, wire::SNAPSHOT, &self.snapshot);
        out.paint(channel, wire::DATA, &self.bytes);
    }
}

/// None: no snapshot can be taken inside a sequence too long to replay.
pub(crate) fn bare_screen(screen: &ghostty_vt::Terminal, form: usize, history: usize) -> Option<Bare> {
    let (form, images) = (form % IMAGES, form >= IMAGES);
    if form == SNAPSHOT {
        let images = if images { crate::images::over(screen) } else { Vec::new() };
        return Some(Bare { screen: screen.snapshot_at_ground()?, images });
    }
    let below = |alternate, history| {
        if images { crate::images::below_text(screen, alternate, history) } else { Vec::new() }
    };
    let below = [below(false, history), if screen.alt_screen() { below(true, 0) } else { Vec::new() }];
    let screen = screen.paint_over(history, form == REFLOW, [&below[0], &below[1]]);
    Some(Bare { screen, images: Vec::new() })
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
    size: (u16, u16),
    display: Display,
    /// An unfinished sequence exceeded continuation tracking; skip its tail.
    pub(crate) recovering: bool,
    /// It shows images and was painted in the middle of an upload: the end of
    /// that upload brings it a new paint.
    missed_upload: bool,
    answers: crate::relay::Answers,
    /// The start of what may be a resize report in its automatic replies.
    unfinished_report: Vec<u8>,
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

/// What viewers are painted with.
struct Now {
    paints: Paints,
    grid: (u16, u16),
    /// They must skip the rest of a sequence too long to replay.
    recovering: bool,
    uploading: bool,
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
}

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
    let address = crate::terminals::address(id);
    let message = if id == caller {
        format!("{address} is the terminal you are in: attached to itself, it would show its own output forever")
    } else {
        format!(
            "{address} already shows the terminal you are in: attached to each other, they would repeat their output forever"
        )
    };
    Err(RpcError::new("refused", message, "attach from another terminal"))
}

impl Core {
    /// Adds a viewer: queues the first paint, then every live byte follows in order.
    pub fn attach(&self, conn: &Arc<Conn>, id: u32, req: AttachRequest) -> Result<u32, RpcError> {
        let mut st = self.lock();
        if let Some(caller) = req.caller {
            refuse_loop(&st, id, caller)?;
        }
        if let Some(t) = st.reg.terminals.get(&id) {
            t.check_program()?;
        }
        if !st.screens.contains_key(&id) {
            return Err(RpcError::new(
                "finished",
                format!("{} has finished", crate::terminals::address(id)),
                format!("read what it left: apc read {}", crate::terminals::address(id)),
            ));
        }
        let channel = conn.new_channel();
        let recovering = st.screens[&id].continuation().is_none();
        let claim = !req.observe
            && (!req.resumed
                || (!st.viewers.get(&id).is_some_and(|vs| vs.iter().any(|v| v.leads))
                    && ((!st.reg.terminals[&id].sized && req.size.0 > 0 && req.size.1 > 0)
                        || req.size == st.screens[&id].size())));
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
            size: req.size,
            display: req.display,
            recovering,
            missed_upload: false,
            answers: Default::default(),
            unfinished_report: Vec::new(),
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
            if v.size_control {
                out.size_marker(channel, &v.size_notice(cols, rows));
            }
            if let Some(paint) = &paint {
                paint.queue(out, channel);
            }
        });
        Ok(channel)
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
                    let late = gate.image_answer(&late, false, None);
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
        let viewers = viewers.get(&id);
        let answers = relay.give_up(|number| {
            viewers.into_iter().flatten().any(|v| v.shows_images() && !v.observe && v.answers.expects(number))
        });
        if !answers.is_empty() {
            let answers = gates.entry(id).or_default().image_answer(&answers, false, None);
            if let Some(link) = st.link(id) {
                link.input(id, &answers);
            }
        }
    }

    /// Program output: through the relay to the screen and every viewer,
    /// then whatever status or title it reported.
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
        let relay = relays.entry(id).or_default();
        relay.win32_input = terminal.as_ref().is_some_and(|t| t.win32_input);
        let viewers_here = viewers.get(&id);
        relay.viewer_answers = !scrolling && viewers_here.into_iter().flatten().any(Viewer::answers_images);
        let (mut recovery_forms, mut then_answers) = ([false; FORMS], false);
        for viewer in viewers_here.into_iter().flatten().filter(|v| v.recovering) {
            recovery_forms[viewer.form()] = true;
            then_answers |= !scrolling && viewer.shows_images() && !viewer.observe;
        }
        let (out, recovered) = if recovery_forms.contains(&true) {
            relay.feed_to_ground(screen, bytes, recovery_forms, then_answers)
        } else {
            (relay.feed(screen, bytes), None)
        };
        if let Some(watchers) = output_watch.get_mut(&id).filter(|_| !scrolling) {
            watchers.retain(|w| w.send(out.clone()).is_ok());
        }
        let (asked, uploading) = (relay.take_asked(), relay.uploading);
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
        let full_screen = screen.alt_screen();
        // Before any repaint below, so it carries the mode this output just set.
        if let Some(t) = terminal.filter(|t| t.win32_input != relay.win32_input) {
            t.win32_input = relay.win32_input;
            self.save(st);
        }
        if full_screen && let Some(t) = st.reg.terminals.get_mut(&id) {
            t.full_screen = true;
        }
        if !reports.is_empty() {
            self.report_status(st, id, &reports, None);
        }
        let (at, missed, recovered) = recovered.map_or((0, false, Paints::default()), |ground| {
            let mut form = 0..;
            let paint = |screen| form.next().zip(screen).map(|(form, screen)| with_state(st, id, form, screen));
            (ground.at, ground.uploading, ground.screens.map(paint))
        });
        let (mut behind, mut late) = (Vec::new(), Vec::new());
        for (index, v) in st.viewers.get_mut(&id).into_iter().flatten().enumerate().filter(|_| !scrolling) {
            let mut from = 0;
            let mut paint = None;
            if v.recovering {
                paint = recovered[v.form()].as_ref();
                if paint.is_none() {
                    continue;
                }
                from = at;
                v.recovering = false;
                v.missed_upload = missed && v.shows_images();
            }
            if v.missed_upload && !uploading {
                late.push(index); // the image is whole, but not in these bytes
                continue;
            }
            v.conn.clone().with(|ob| {
                if let Some(paint) = paint {
                    paint.queue(ob, v.channel);
                }
                if !ob.data(v.channel, &out[from..]) {
                    behind.push(index);
                } else if !v.observe {
                    let (_, end) = ob.position(v.channel);
                    for asked in asked.iter().filter(|asked| asked.at > from || from == 0) {
                        v.answers.expect(asked, v.answers_images(), end - (out.len() - asked.at) as u64);
                    }
                }
            });
        }
        if !behind.is_empty() || !late.is_empty() {
            let now = paints(st, id, behind.iter().chain(&late).map(|&index| &st.viewers[&id][index]));
            let viewers = st.viewers.get_mut(&id).expect("viewers with queued output");
            for index in behind {
                let v = &mut viewers[index];
                v.conn.clone().with(|ob| v.recover(ob, &now));
            }
            for index in late {
                let v = &mut viewers[index];
                v.conn.clone().with(|ob| v.repaint(ob, &now));
            }
        }
        self.settle_images(st, id);
        if let Some(title) = title {
            st.reg.terminals.get_mut(&id).expect("live terminal").title = title.clone();
            self.save_soon();
            self.emit(st, "title", id, serde_json::json!({"title": title}));
        }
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
        let (mut applied, mut word_changed) = (false, false);
        for r in reports {
            let was = word(st);
            let t = st.reg.terminals.get_mut(&id).expect("live terminal");
            let change = match source {
                None => crate::status::apply(t, r),
                Some(source) => match crate::status::apply_from(t, r, source) {
                    Some(change) => change,
                    None => continue,
                },
            };
            applied = true;
            self.status_changed(st, id, change);
            word_changed |= word(st) != was;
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
        if change.turn_ended {
            let state = status.map(|s| s.state);
            self.emit(st, "turn", id, serde_json::json!({"turn": turn, "state": state}));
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

    pub fn viewer_input(&self, conn: &Arc<Conn>, channel: u32, bytes: &[u8], automatic: bool) {
        let mut st = self.lock();
        let Some((id, index, viewer)) = Self::viewer(&mut st, conn, channel) else { return };
        if viewer.observe || bytes.is_empty() {
            return;
        }
        let (bytes, answered) = if automatic {
            // The core reports the grid: a follower's local one can differ from it.
            let bytes = crate::relay::without_split_resize_reports(&mut viewer.unfinished_report, bytes);
            if bytes.is_empty() {
                return;
            }
            viewer.answers.input(&bytes, true)
        } else {
            let input = viewer.answers.input(bytes, false);
            self.apply_size(&mut st, id, index);
            input
        };
        let mut now = Vec::new();
        let mut from = 0;
        let viewer = Some((conn, channel));
        // Insert at the complete answer, before any trailing unfinished APC.
        // Queue both through the gate so expiry cannot overtake them.
        for (end, query) in answered {
            now.extend(st.gates.entry(id).or_default().image_answer(&bytes[from..end], !automatic, viewer));
            let waited = st.relays.get_mut(&id).map(|r| r.answered(&[(end, query)])).unwrap_or_default();
            now.extend(st.gates.entry(id).or_default().image_answer(&waited, false, None));
            from = end;
        }
        now.extend(st.gates.entry(id).or_default().viewer_from(&bytes[from..], !automatic, viewer));
        if let Some(link) = st.link(id) {
            link.input(id, &now);
        }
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

    /// Focus changes count as activity, and reach programs that asked for them.
    pub fn viewer_focus(&self, conn: &Arc<Conn>, channel: u32, focused: bool) {
        let mut st = self.lock();
        let id = if focused {
            self.touch(&mut st, conn, channel, |_| {})
        } else {
            Self::viewer(&mut st, conn, channel).filter(|(_, _, v)| !v.observe).map(|(id, _, _)| id)
        };
        if let Some(id) = id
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
        let mut touched = Vec::new();
        for (id, vs) in st.viewers.iter_mut() {
            let mut answering_left = false;
            vs.retain(|v| {
                let leaves = Arc::ptr_eq(&v.conn, conn) && channel.is_none_or(|c| c == v.channel);
                answering_left |= leaves && !v.observe;
                !leaves
            });
            if answering_left {
                touched.push(*id);
            }
        }
        st.viewers.retain(|_, vs| !vs.is_empty());
        for id in touched {
            self.answer_display_change(&mut st, id, false);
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
        let cell = viewers[leader].display.cell;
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
        let first_size = valid_size && !rec.sized;
        if valid_size {
            rec.sized = true;
        }
        let cell = cell.or(rec.cell);
        let pixels_changed = cell != rec.cell && !crate::platform::CONPTY;
        rec.cell = cell;
        if rec.dark.replace(dark) != Some(dark) || pixels_changed {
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

/// Keep DA1 and image-related status replies behind queued viewer answers.
fn ordered_replies(gate: &mut crate::input::Gate, replies: &[u8]) -> Vec<u8> {
    let marker_len =
        if gate.has_queued_image_answer() { crate::relay::waiting_reply_len } else { crate::relay::da1_len };
    let mut now = Vec::with_capacity(replies.len());
    let mut i = 0;
    while i < replies.len() {
        if let Some(n) = marker_len(&replies[i..]) {
            now.extend(gate.viewer(&replies[i..i + n], false));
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

/// The paints these viewers need, without history except in a snapshot.
fn paints<'a>(st: &State, id: u32, viewers: impl Iterator<Item = &'a Viewer>) -> Now {
    let mut paints = Paints::default();
    for form in viewers.map(Viewer::form) {
        if paints[form].is_none() {
            paints[form] = paint(st, id, 0, form);
        }
    }
    Now {
        paints,
        grid: st.reg.terminals.get(&id).map_or((0, 0), |t| (t.cols, t.rows)),
        recovering: st.screens.get(&id).is_some_and(|s| s.continuation().is_none()),
        uploading: st.relays.get(&id).is_some_and(|r| r.uploading),
    }
}

/// The screen with its state, then the start of a sequence that live bytes finish.
fn paint(st: &State, id: u32, history: usize, form: usize) -> Option<Paint> {
    #[cfg(test)]
    tests::PAINTS.with(|n| n.set(n.get() + 1));
    let screen = &st.screens[&id];
    let mut paint = with_state(st, id, form, bare_screen(screen, form, history)?);
    paint.bytes.extend(match st.relays.get(&id) {
        Some(relay) => relay.continuation(screen),
        None => screen.continuation().unwrap_or_default(),
    });
    Some(paint)
}

fn with_state(st: &State, id: u32, form: usize, Bare { screen, images }: Bare) -> Paint {
    if form % IMAGES != SNAPSHOT {
        return Paint { snapshot: Vec::new(), bytes: paint_state(st, id, screen) };
    }
    let mut snapshot = (screen.len() as u32).to_le_bytes().to_vec();
    snapshot.extend(screen);
    let mut bytes = paint_state(st, id, Vec::new());
    bytes.extend(images);
    Paint { snapshot, bytes }
}

/// The screen, then the latest 7501 report of every record and whether the
/// program wants win32 key events (both pass through to viewers, so a new one
/// must see them too; a viewer repainted after falling behind gets the mode
/// either way).
fn paint_state(st: &State, id: u32, screen: Vec<u8>) -> Vec<u8> {
    // A backlog may have ended in any parser state, not at an escape boundary.
    let mut paint = vec![0x18];
    paint.extend(screen);
    let t = &st.reg.terminals[&id];
    paint.extend(if t.win32_input { b"\x1b[?9001h" } else { b"\x1b[?9001l" });
    let root = t.status.iter().map(|s| ("", s));
    for (rid, status) in root.chain(t.records.iter().map(|(k, s)| (k.as_str(), s))) {
        paint.extend(status.encode(rid).as_bytes());
    }
    paint
}
