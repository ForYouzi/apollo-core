//! What a program does besides drawing: it rings, notifies, writes the clipboard.

use super::{Hooks, Terminal, ffi, string};
use std::ffi::c_void;

/// What a program does to the person's machine rather than to the screen.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    Bell,
    /// OSC 9 or 777; `title` is empty when it gave none.
    Notify {
        title: String,
        body: String,
    },
    /// What OSC 52 puts on the clipboard; `None`: over `CLIPBOARD_MAX_BYTES`.
    Clipboard(Option<Vec<u8>>),
}

/// An effect, and what the program had said before it since the last call.
#[derive(Clone, Debug, PartialEq)]
pub struct PlacedEffect {
    pub what: Effect,
    /// So many of the reports in `take_status_reports`.
    pub after_reports: usize,
    /// After a change in `take_title_changed` or `take_progress`, which come after all reports.
    pub last: bool,
}

pub const CLIPBOARD_MAX_BYTES: usize = 1 << 20;
/// How many effects are kept until they are taken: later ones are dropped.
pub const MAX_EFFECTS: usize = 10;

#[repr(C)]
struct DesktopNotification {
    size: usize,
    title: ffi::Str,
    body: ffi::Str,
}

#[repr(C)]
struct ClipboardContent {
    mime: ffi::Str,
    data: ffi::Str,
}

/// The start of it: more follows.
#[repr(C)]
struct ClipboardWrite {
    size: usize,
    location: i32,
    contents: *const ClipboardContent,
    contents_len: usize,
}

/// Has Ghostty call us; what it calls with is already set.
pub(super) fn listen(raw: ffi::Terminal) {
    const BELL: i32 = 2;
    const CLIPBOARD_WRITE: i32 = 26;
    const DESKTOP_NOTIFICATION: i32 = 29;
    unsafe {
        ffi::ghostty_terminal_set(raw, BELL, on_bell as *const c_void);
        ffi::ghostty_terminal_set(raw, CLIPBOARD_WRITE, on_clipboard_write as *const c_void);
        ffi::ghostty_terminal_set(raw, DESKTOP_NOTIFICATION, on_notification as *const c_void);
    }
}

fn effect(ud: *mut c_void, what: impl FnOnce() -> Effect) {
    let hooks = unsafe { &mut *ud.cast::<Hooks>() };
    if hooks.effects.len() < MAX_EFFECTS {
        let last = hooks.title_changed || hooks.progress.is_some();
        hooks.effects.push(PlacedEffect { what: what(), after_reports: hooks.statuses.len(), last });
    }
}

extern "C" fn on_bell(_: ffi::Terminal, ud: *mut c_void) {
    effect(ud, || Effect::Bell);
}

extern "C" fn on_notification(_: ffi::Terminal, ud: *mut c_void, n: *const DesktopNotification) {
    let n = unsafe { &*n };
    effect(ud, || Effect::Notify { title: string(&n.title), body: string(&n.body) });
}

/// Only the clipboard itself (0), not the selection; emptying it is no write.
extern "C" fn on_clipboard_write(_: ffi::Terminal, ud: *mut c_void, write: *const ClipboardWrite) {
    let write = unsafe { &*write };
    if write.location != 0 || write.contents.is_null() || write.contents_len == 0 {
        return;
    }
    let data = unsafe { &(*write.contents).data };
    let bytes = match data.len {
        0 => &[],
        len => unsafe { std::slice::from_raw_parts(data.ptr, len) },
    };
    effect(ud, || Effect::Clipboard((bytes.len() <= CLIPBOARD_MAX_BYTES).then(|| bytes.to_vec())));
}

impl Terminal {
    /// The effects since the last call, in order.
    pub fn take_effects(&mut self) -> Vec<PlacedEffect> {
        std::mem::take(&mut self.hooks.effects)
    }
}
