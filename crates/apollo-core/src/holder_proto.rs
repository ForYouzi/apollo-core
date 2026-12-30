//! Core ↔ holder wire: `[kind u8][terminal u32 LE][len u32 LE][payload]`.
//! Control payloads are JSON, terminal bytes are raw. `VERSION` is checked in
//! `Hello`/`Welcome` and is separate from ownership (the newest `Hello` owns).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{self, Read};

pub const VERSION: u32 = 2;
const MAX_PAYLOAD: usize = 16 << 20;

// core → holder
pub const HELLO: u8 = 1;
pub const SPAWN: u8 = 2;
pub const INPUT: u8 = 3;
pub const RESIZE: u8 = 4;
pub const SIGNAL: u8 = 5;
pub const RELEASE: u8 = 6;
pub const GOODBYE: u8 = 7;
/// Which process group has the terminal now (a shell got its prompt back?).
pub const FOREGROUND: u8 = 8;
/// An older build: take no new terminals, exit once the last one is gone.
pub const DRAIN: u8 = 9;
/// INPUT of viewers that count theirs, see `typed`.
pub const TYPED: u8 = 10;
// holder → core
pub const WELCOME: u8 = 101;
pub const TAIL: u8 = 102;
pub const OUTPUT: u8 = 103;
pub const SPAWNED: u8 = 104;
pub const SPAWN_FAILED: u8 = 105;
pub const EXITED: u8 = 106;
pub const BYE: u8 = 107;
pub const FOREGROUND_IS: u8 = 108;

#[derive(Serialize, Deserialize)]
pub struct Hello {
    pub version: u32,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Spawn {
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub cwd: String,
    pub cols: u16,
    pub rows: u16,
    /// The whole grid in pixels, when a viewer told its cell size (not on Windows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xpixel: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ypixel: Option<u16>,
}

#[derive(Serialize, Deserialize)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
    /// The whole grid in pixels, when a viewer told its cell size (not on Windows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xpixel: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ypixel: Option<u16>,
}

#[derive(Serialize, Deserialize)]
pub struct Signal {
    pub signal: i32,
}

#[derive(Serialize, Deserialize, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Goodbye {
    /// The core is restarting on purpose; its screens are saved.
    Handover,
    /// Server stop: the holder exits.
    Shutdown,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct Exit {
    pub code: Option<i32>,
    pub signal: Option<i32>,
}

#[derive(Serialize, Deserialize)]
pub struct Welcome {
    pub version: u32,
    /// Random per holder process: a different one means the old holder is gone.
    pub instance: String,
    pub pid: u32,
    /// Which binary it runs (see client::build_id); a core of another build
    /// starts a new holder for new terminals and lets this one drain.
    pub build: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login_session: Option<crate::platform::LoginSession>,
    pub draining: bool,
    /// How the previous core left: "none", "handover" or "crash".
    pub previous: String,
    pub terminals: Vec<HeldTerminal>,
}

/// One terminal the holder runs; a `TAIL` frame with its recent output follows the welcome.
#[derive(Serialize, Deserialize)]
pub struct HeldTerminal {
    pub id: u32,
    pub pid: u32,
    pub cols: u16,
    pub rows: u16,
    pub exit: Option<Exit>,
    /// Raw stream position of the first byte in this terminal's `TAIL` frame.
    pub raw_offset: u64,
    /// Raw stream position up to which the handover snapshot covers output.
    pub saved_offset: u64,
    /// How much its program got from each viewer that counts.
    #[serde(default)]
    pub typed: Counts,
}

/// How much each viewer typed, by its `input_id`, the latest last.
pub type Counts = Vec<(String, u64)>;

/// `bytes` for the program, and how much of what each viewer sent is done with them. The holder does
/// both in one step, so after a crash of core its count is what the program has.
pub fn typed(id: u32, counts: &[(String, u64)], bytes: &[u8]) -> Vec<u8> {
    let counts = serde_json::to_vec(counts).expect("names and numbers");
    frame(TYPED, id, &[&(counts.len() as u32).to_le_bytes(), &counts[..], bytes].concat())
}

pub fn read_typed(payload: &[u8]) -> io::Result<(Counts, &[u8])> {
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "a broken frame of typing");
    let (len, rest) = payload.split_first_chunk().ok_or_else(bad)?;
    let (counts, bytes) = rest.split_at_checked(u32::from_le_bytes(*len) as usize).ok_or_else(bad)?;
    Ok((parse(counts)?, bytes))
}

/// Adds to a viewer's count. The one that typed last stands last, and too many lose the first.
pub fn count(typed: &mut Counts, input: &str, bytes: u64) {
    let before = typed.iter().position(|(of, _)| of == input).map_or(0, |at| typed.remove(at).1);
    if typed.len() >= 256 {
        typed.remove(0);
    }
    typed.push((input.to_owned(), before + bytes));
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Foreground {
    /// -1 when there is none or the terminal is gone.
    pub pgid: i32,
    /// The processes of its job, which only the holder can read (Windows).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<u32>,
}

impl Foreground {
    pub const UNKNOWN: Foreground = Foreground { pgid: -1, members: Vec::new() };
}

#[derive(Serialize, Deserialize)]
pub struct Spawned {
    pub pid: u32,
}

#[derive(Serialize, Deserialize)]
pub struct SpawnFailed {
    pub error: String,
    pub cause: Cause,
    /// No holder said so: core can't tell whether the program started.
    #[serde(skip)]
    pub uncertain: bool,
}

impl SpawnFailed {
    pub fn new(error: impl Into<String>, cause: Cause) -> SpawnFailed {
        SpawnFailed { error: error.into(), cause, uncertain: false }
    }
    pub fn uncertain(error: impl Into<String>) -> SpawnFailed {
        SpawnFailed { uncertain: true, ..Self::new(error, Cause::Unknown) }
    }
}

/// Why a program could not start.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Cause {
    /// The program isn't there, or its interpreter isn't.
    NoProgram,
    /// The folder to start in isn't there, or is no folder.
    NoFolder,
    /// The program can't be run, or the folder can't be entered.
    Denied,
    Unknown,
}

impl Cause {
    /// From the system's error for a start in `folder`, and a look at that folder.
    pub fn of(e: &io::Error, folder: &str) -> Cause {
        use io::ErrorKind::{NotADirectory, NotFound, PermissionDenied};
        match std::fs::metadata(folder) {
            Ok(folder) if !folder.is_dir() => return Cause::NoFolder,
            Err(e) if matches!(e.kind(), NotFound | NotADirectory) => return Cause::NoFolder,
            _ => {}
        }
        match e.kind() {
            PermissionDenied => Cause::Denied,
            NotADirectory if crate::platform::NO_ENTRY_IS_NO_DIRECTORY => Cause::Denied,
            NotFound | NotADirectory => Cause::NoProgram,
            _ => Cause::Unknown,
        }
    }
}

impl From<Cause> for serde_json::Value {
    fn from(cause: Cause) -> Self {
        serde_json::json!(cause)
    }
}

pub fn frame(kind: u8, id: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(9 + payload.len());
    out.push(kind);
    out.extend_from_slice(&id.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

pub fn json_frame(kind: u8, id: u32, msg: &impl Serialize) -> Vec<u8> {
    frame(kind, id, &serde_json::to_vec(msg).expect("serializable"))
}

/// Reads one frame; `Ok(None)` at a clean end of stream.
pub fn read(r: &mut impl Read) -> io::Result<Option<(u8, u32, Vec<u8>)>> {
    let mut header = [0u8; 9];
    match r.read_exact(&mut header) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let id = u32::from_le_bytes(header[1..5].try_into().unwrap());
    let len = u32::from_le_bytes(header[5..9].try_into().unwrap()) as usize;
    if len > MAX_PAYLOAD {
        return Err(io::Error::other(format!("holder frame of {len} bytes")));
    }
    let mut payload = vec![0; len];
    r.read_exact(&mut payload)?;
    Ok(Some((header[0], id, payload)))
}

pub fn parse<T: serde::de::DeserializeOwned>(payload: &[u8]) -> io::Result<T> {
    serde_json::from_slice(payload).map_err(|e| crate::logs::invalid("a frame", &e))
}
