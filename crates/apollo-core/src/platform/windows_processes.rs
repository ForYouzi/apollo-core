//! The processes of a terminal and what they are, read when asked.

use super::windows::check;
use crate::api::ProcessInfo;
use std::ffi::c_void;
use std::mem::{MaybeUninit, size_of, zeroed};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows_sys::Wdk::System::Threading::{NtQueryInformationProcess, ProcessBasicInformation};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
use windows_sys::Win32::System::Threading::*;

/// Windows suspends no jobs.
pub(crate) fn job_members(_root: u32, _group: i32) -> Vec<super::JobMember> {
    Vec::new()
}

/// The terminal's processes: its `job`, and what left it but carries `scope`.
/// And how to read one: None once it is gone.
pub fn terminal_processes(
    root: u32,
    mut job: Vec<u32>,
    scope: Option<String>,
) -> (Vec<u32>, impl Fn(u32) -> Option<ProcessInfo>) {
    job.push(root);
    job.extend(crate::sweep::members(scope.as_slice()).into_iter().map(|pid| pid as u32));
    let live = live();
    let read = move |pid| {
        let p = live.iter().find(|p| p.pid == pid)?;
        let started = started(pid)?;
        let startup = startup(pid);
        Some(ProcessInfo {
            pid,
            parent: p.parent,
            name: p.name.clone(),
            argv: startup.as_ref().and_then(Startup::argv),
            command_line: startup.as_ref().map(|s| String::from_utf16_lossy(&s.command_line)),
            cwd: startup.map(|s| s.cwd),
            // From 100 ns since 1601 to ms since 1970.
            started_ms: started.map(|t| (t / 10_000).saturating_sub(11_644_473_600_000)),
            ..Default::default()
        })
    };
    (job, read)
}

/// See unix_processes.rs: exact here.
pub(crate) fn starts_early_ms() -> u64 {
    0
}

struct Live {
    pid: u32,
    /// 0 once its number went to a process that started later.
    parent: u32,
    started: Option<u64>,
    name: String,
}

fn live() -> Vec<Live> {
    let mut all: Vec<Live> = snapshot()
        .into_iter()
        .filter_map(|e| {
            let name: Vec<u16> = e.szExeFile.iter().copied().take_while(|c| *c != 0).collect();
            let started = started(e.th32ProcessID)?;
            let name = String::from_utf16_lossy(&name);
            Some(Live { pid: e.th32ProcessID, parent: e.th32ParentProcessID, started, name })
        })
        .collect();
    let starts: std::collections::HashMap<u32, u64> = all.iter().filter_map(|p| Some((p.pid, p.started?))).collect();
    for p in &mut all {
        if starts.get(&p.parent).zip(p.started).is_some_and(|(parent, own)| *parent > own) {
            p.parent = 0;
        }
    }
    all
}

/// Every live process as `crate::sweep` wants them: (pid, parent pid, start).
pub(crate) fn processes() -> Vec<(i32, i32, u64)> {
    live().into_iter().map(|p| (p.pid as i32, p.parent as i32, p.started.unwrap_or(u64::MAX))).collect()
}

pub(crate) fn end_process(pid: i32) {
    unsafe {
        let process = OpenProcess(PROCESS_TERMINATE, 0, pid as u32);
        if !process.is_null() {
            let process = OwnedHandle::from_raw_handle(process);
            TerminateProcess(process.as_raw_handle(), 1);
        }
    }
}

/// Every process of the machine, as one snapshot has them.
pub(super) fn snapshot() -> Vec<PROCESSENTRY32W> {
    let mut all = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return all;
        }
        let snap = OwnedHandle::from_raw_handle(snap);
        let mut entry: PROCESSENTRY32W = zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snap.as_raw_handle(), &mut entry);
        while ok != 0 {
            all.push(entry);
            ok = Process32NextW(snap.as_raw_handle(), &mut entry);
        }
    }
    all
}

/// When `pid` started, in 100 ns since 1601: `Some(None)` when Windows won't
/// say, None once it is gone.
fn started(pid: u32) -> Option<Option<u64>> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return (GetLastError() != ERROR_INVALID_PARAMETER).then_some(None);
        }
        let _process = OwnedHandle::from_raw_handle(h);
        let [mut start, mut exit, mut kernel, mut user]: [FILETIME; 4] = zeroed();
        if check(GetProcessTimes(h, &mut start, &mut exit, &mut kernel, &mut user)).is_err() {
            return Some(None);
        }
        let time = |t: FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
        (time(exit) == 0).then(|| Some(time(start)))
    }
}

/// How a process was started, and its folder now, from its own memory.
pub(crate) struct Startup {
    pub image: String,
    pub cwd: String,
    pub command_line: Vec<u16>,
}

impl Startup {
    pub fn argv(&self) -> Option<Vec<String>> {
        if self.command_line.is_empty() {
            return None; // Windows would split our own instead
        }
        let argv = super::split_command_line(self.command_line.clone()).ok()?;
        Some(argv.into_iter().map(|arg| arg.to_string_lossy().into_owned()).collect())
    }
}

/// None when Windows refuses, and for a 32-bit process, whose own copy of
/// this lives elsewhere.
pub(crate) fn startup(pid: u32) -> Option<Startup> {
    let memory = Memory::open(pid)?;
    let at = memory.parameters()?;
    let params: RTL_USER_PROCESS_PARAMETERS = memory.value(at)?;
    // CurrentDirectory.DosPath: right after the standard handles, in what the SDK calls Reserved2.
    let mut cwd = String::from_utf16(&memory.text(memory.value(at.wrapping_add(0x38))?)?).ok()?;
    if cwd.len() > 3 && cwd.ends_with('\\') {
        cwd.pop(); // Windows keeps C:\dir\; only a drive's root has one
    }
    Some(Startup {
        image: String::from_utf16(&memory.text(params.ImagePathName)?).ok()?,
        cwd,
        command_line: memory.text(params.CommandLine)?,
    })
}

/// NUL-separated `KEY=value` entries.
pub(crate) fn environ(pid: i32) -> Option<Vec<u8>> {
    let memory = Memory::open(pid as u32)?;
    let at = memory.parameters()?;
    // Environment and EnvironmentSize, which the SDK leaves out.
    let block: *const u8 = memory.value(at.wrapping_add(0x80))?;
    let size: usize = memory.value(at.wrapping_add(0x3f0))?;
    if block.is_null() || size > 4 << 20 {
        return None;
    }
    Some(String::from_utf16_lossy(&memory.units(block, size / 2)?).into_bytes())
}

/// A 64-bit process whose memory can be read.
struct Memory(OwnedHandle);

impl Memory {
    fn open(pid: u32) -> Option<Memory> {
        let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, 0, pid) };
        if raw.is_null() {
            return None;
        }
        let process = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut wow64 = 0;
        (unsafe { IsWow64Process(raw, &mut wow64) } != 0 && wow64 == 0).then_some(Memory(process))
    }

    fn read(&self, at: *const c_void, into: *mut c_void, len: usize) -> bool {
        let mut n = 0;
        unsafe { ReadProcessMemory(self.0.as_raw_handle(), at, into, len, &mut n) != 0 && n == len }
    }

    /// Only for types that any bytes are a value of.
    fn value<T>(&self, at: *const u8) -> Option<T> {
        let mut v = MaybeUninit::<T>::uninit();
        self.read(at.cast(), v.as_mut_ptr().cast(), size_of::<T>()).then(|| unsafe { v.assume_init() })
    }

    fn units(&self, at: *const u8, len: usize) -> Option<Vec<u16>> {
        let mut buf = vec![0u16; len];
        (len == 0 || self.read(at.cast(), buf.as_mut_ptr().cast(), len * 2)).then_some(buf)
    }

    fn text(&self, s: UNICODE_STRING) -> Option<Vec<u16>> {
        self.units(s.Buffer.cast(), s.Length as usize / 2)
    }

    /// Where its RTL_USER_PROCESS_PARAMETERS are.
    fn parameters(&self) -> Option<*const u8> {
        let mut basic: PROCESS_BASIC_INFORMATION = unsafe { zeroed() };
        let size = size_of::<PROCESS_BASIC_INFORMATION>() as u32;
        let status = unsafe {
            let h = self.0.as_raw_handle();
            NtQueryInformationProcess(h, ProcessBasicInformation, (&raw mut basic).cast(), size, &mut 0)
        };
        if status != 0 || basic.PebBaseAddress.is_null() {
            return None;
        }
        let peb: PEB = self.value(basic.PebBaseAddress.cast())?;
        Some(peb.ProcessParameters.cast_const().cast())
    }
}

/// There are no groups here: one process is in front.
pub fn group_of(pid: u32) -> i32 {
    pid as i32
}

pub fn group_lives(_group: i32) -> bool {
    true
}

/// Nothing collects lines for a program here with a limit.
pub fn line_limit(_pid: u32) -> Option<usize> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_that_left_its_job_is_found_by_its_token() {
        let token = crate::sweep::token();
        // `cmd /c ping`: the child carries it too.
        let mut child = std::process::Command::new("cmd")
            .args(["/c", "ping -n 30 127.0.0.1 >nul"])
            .env(crate::sweep::VAR, &token)
            .spawn()
            .unwrap();
        let start = std::time::Instant::now();
        let mut found = Vec::new();
        while found.len() < 2 && start.elapsed().as_secs() < 10 {
            std::thread::sleep(std::time::Duration::from_millis(50));
            found = crate::sweep::members(std::slice::from_ref(&token));
        }
        let ping = found.iter().find(|pid| **pid != child.id() as i32).copied();
        let startup = startup(child.id());
        for pid in &found {
            let _ = std::process::Command::new("taskkill").args(["/F", "/PID", &pid.to_string()]).output();
        }
        let _ = child.wait();
        assert!(found.contains(&(child.id() as i32)) && ping.is_some(), "{found:?}");
        assert!(startup.unwrap().image.to_lowercase().ends_with(r"\cmd.exe"));
    }
}
