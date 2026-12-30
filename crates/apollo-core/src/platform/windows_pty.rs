//! Windows terminals: ConPTY, command-line quoting, and process jobs.

use super::windows::{check, wide};
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::mem::{size_of, zeroed};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::Arc;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Console::*;
use windows_sys::Win32::System::JobObjects::*;
use windows_sys::Win32::System::Pipes::*;
use windows_sys::Win32::System::Threading::*;

type CreatePc = unsafe extern "system" fn(COORD, HANDLE, HANDLE, u32, *mut HPCON) -> i32;
type ResizePc = unsafe extern "system" fn(HPCON, COORD) -> i32;
type ClosePc = unsafe extern "system" fn(HPCON);

struct ConPty {
    create: CreatePc,
    resize: ResizePc,
    close: ClosePc,
}

/// The ConPTY shipped beside apc (`conpty\conpty.dll`): Windows' own drops
/// input escape sequences agents answer with. Windows' own if none is there.
/// A broken or incompatible one fails each start, never the process.
fn conpty() -> io::Result<&'static ConPty> {
    use windows_sys::Win32::System::LibraryLoader::*;
    static API: std::sync::OnceLock<Result<ConPty, String>> = std::sync::OnceLock::new();
    let api = API.get_or_init(|| {
        let bundled = std::env::current_exe()
            .ok()
            .and_then(|e| Some(e.parent()?.join(r"conpty\conpty.dll")))
            .filter(|p| p.is_file());
        let from = bundled.as_ref().map_or_else(|| "kernel32.dll".into(), |p| p.display().to_string());
        // SAFETY: the names are NUL-terminated wide strings that outlive the
        // calls; a loaded module stays loaded for the life of the process.
        let module = unsafe {
            match &bundled {
                Some(dll) => LoadLibraryW(wide(dll.as_os_str()).as_ptr()),
                None => GetModuleHandleW(wide("kernel32.dll".as_ref()).as_ptr()),
            }
        };
        if module.is_null() {
            return Err(format!("cannot load ConPTY from {from}: {}", io::Error::last_os_error()));
        }
        type Proc = unsafe extern "system" fn() -> isize;
        // SAFETY: `module` is loaded; each name is a C string literal.
        let get = |name: &std::ffi::CStr| {
            unsafe { GetProcAddress(module, name.as_ptr().cast()) }.ok_or_else(|| format!("{from} has no {name:?}"))
        };
        // SAFETY: these exports have exactly these signatures (consoleapi.h).
        unsafe {
            Ok(ConPty {
                create: std::mem::transmute::<Proc, CreatePc>(get(c"CreatePseudoConsole")?),
                resize: std::mem::transmute::<Proc, ResizePc>(get(c"ResizePseudoConsole")?),
                close: std::mem::transmute::<Proc, ClosePc>(get(c"ClosePseudoConsole")?),
            })
        }
    });
    api.as_ref().map_err(|e| io::Error::other(e.clone()))
}

/// Closes once: when its program ended (so the last output arrives and its
/// reader ends), or when the terminal is let go.
struct PseudoConsole(std::sync::Mutex<Option<usize>>);

impl PseudoConsole {
    fn close(&self) {
        if let Some(hpc) = self.0.lock().unwrap_or_else(|p| p.into_inner()).take() {
            // A console exists only if ConPTY loaded.
            if let Ok(api) = conpty() {
                unsafe { (api.close)(hpc as HPCON) };
            }
        }
    }
}

impl Drop for PseudoConsole {
    fn drop(&mut self) {
        self.close();
    }
}

/// A program on its own pseudo console, everything it starts in one job.
pub struct Pty {
    console: Arc<PseudoConsole>,
    input: File,
    output: File,
    job: OwnedHandle,
    pid: u32,
}

pub struct Process {
    pid: u32,
    handle: OwnedHandle,
    console: Arc<PseudoConsole>,
}

impl Process {
    pub fn id(&self) -> u32 {
        self.pid
    }
}

/// `program` as Windows starts it: found on PATH with PATHEXT, batch files
/// through cmd (npm installs agents as `.cmd` shims).
fn command_line(argv: &[String], env: &BTreeMap<String, String>) -> io::Result<Vec<u16>> {
    let program = argv.first().ok_or_else(|| io::Error::other("empty argv"))?;
    let path = env.iter().find(|(k, _)| k.eq_ignore_ascii_case("PATH")).map(|(_, v)| v.clone()).unwrap_or_default();
    let exts = env
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("PATHEXT"))
        .map_or(".COM;.EXE;.BAT;.CMD".into(), |(_, v)| v.clone());
    let found = resolve(program, &path, &exts).ok_or_else(|| {
        // Given by its path it may be there, though we can't look.
        let names = if is_path(program) { with_exts(Path::new(program), &exts) } else { Vec::new() };
        let denied = |e: &io::Error| e.kind() == io::ErrorKind::PermissionDenied;
        names
            .iter()
            .find_map(|name| name.metadata().err().filter(denied))
            .unwrap_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("{program}: not found on PATH")))
    })?;
    let ext = found.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if ext == "cmd" || ext == "bat" {
        return batch_line(&found, &argv[1..]).map(|l| wide(l.as_ref()));
    }
    if super::is_shell_line(argv) {
        return Ok(wide(format!("{} /d /s /c \"{}\"", quote(&found.display().to_string()), argv[4]).as_ref()));
    }
    let line: Vec<String> =
        std::iter::once(found.display().to_string()).chain(argv[1..].iter().cloned()).map(|a| quote(&a)).collect();
    Ok(wide(line.join(" ").as_ref()))
}

/// A .cmd/.bat (how npm installs agents) runs through cmd, which reads
/// `& | < > ^ %` itself: each argument is quoted, `"` doubled and `%`
/// defused, so a prompt arrives as one literal argument (the scheme Rust's
/// std uses since BatBadBut). cmd can't carry a line break in an argument.
fn batch_line(script: &Path, args: &[String]) -> io::Result<String> {
    // By its path: Windows would look in the current folder before its own.
    let system = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let mut line = format!("\"{system}\\System32\\cmd.exe\" /e:ON /v:OFF /d /c \"\"{}\"", script.display());
    for arg in args {
        if arg.contains(['\r', '\n', '\0']) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is a batch file: it can't take an argument with a line break", script.display()),
            ));
        }
        let plain =
            |c: char| c.is_ascii_alphanumeric() || r"#$*+-./:?@\_".contains(c) || !c.is_ascii() && !c.is_control();
        let quoted = arg.is_empty() || arg.ends_with('\\') || !arg.chars().all(plain);
        line.push(' ');
        if quoted {
            line.push('"');
        }
        let mut slashes = 0;
        for c in arg.chars() {
            match c {
                '\\' => slashes += 1,
                '"' => {
                    line.push_str(&"\\".repeat(slashes));
                    line.push('"'); // doubled
                    slashes = 0;
                }
                // `%cd:~,%` expands to nothing, so `%VAR%` can't pair up.
                '%' => {
                    line.push_str("%%cd:~,");
                    slashes = 0;
                }
                _ => slashes = 0,
            }
            line.push(c);
        }
        if quoted {
            line.push_str(&"\\".repeat(slashes));
            line.push('"');
        }
    }
    line.push('"');
    Ok(line)
}

pub(super) fn resolve(program: &str, path: &str, exts: &str) -> Option<PathBuf> {
    let there = |base: &Path| with_exts(base, exts).into_iter().find(|name| name.is_file());
    if is_path(program) {
        return there(Path::new(program));
    }
    // An empty one would be the current folder, and a project can have a program of any name.
    std::env::split_paths(path).filter(|dir| dir.is_absolute()).find_map(|dir| there(&dir.join(program)))
}

fn is_path(program: &str) -> bool {
    let program = Path::new(program);
    program.components().count() > 1 || program.is_absolute()
}

/// The files `base` can mean, in order: itself if it has an extension, then with each of PATHEXT.
fn with_exts(base: &Path, exts: &str) -> Vec<PathBuf> {
    let itself = base.extension().map(|_| base.to_path_buf());
    let added = exts.split(';').filter(|e| !e.is_empty()).map(|e| PathBuf::from(format!("{}{e}", base.display())));
    itself.into_iter().chain(added).collect()
}

/// One argument as Windows' command line parsing reads it back.
pub(super) fn quote(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.into();
    }
    let mut out = String::from("\"");
    let mut slashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => slashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(slashes * 2 + 1));
                out.push('"');
                slashes = 0;
            }
            c => {
                out.push_str(&"\\".repeat(slashes));
                out.push(c);
                slashes = 0;
            }
        }
    }
    out.push_str(&"\\".repeat(slashes * 2));
    out.push('"');
    out
}

pub(super) fn env_block(env: &BTreeMap<String, String>) -> Vec<u16> {
    let mut block: Vec<u16> = Vec::new();
    for (k, v) in env {
        block.extend(format!("{k}={v}").encode_utf16());
        block.push(0);
    }
    block.push(0);
    block
}

pub fn spawn_pty(
    argv: &[String],
    env: &BTreeMap<String, String>,
    cwd: &str,
    (cols, rows): (u16, u16),
    _pixels: (u16, u16),
) -> io::Result<(Pty, Process)> {
    let mut cmd = command_line(argv, env)?;
    let mut block = env_block(env);
    let cwd = wide(cwd.as_ref());
    unsafe {
        // Ctrl+C ignored is inherited (an ssh session sets it): the program
        // inherits ours, so take Ctrl+C again.
        SetConsoleCtrlHandler(None, 0);
        let (mut in_r, mut in_w, mut out_r, mut out_w) = (null_mut(), null_mut(), null_mut(), null_mut());
        check(CreatePipe(&mut in_r, &mut in_w, null(), 0))?;
        check(CreatePipe(&mut out_r, &mut out_w, null(), 0))?;
        let (in_r, input, output, out_w) = (
            OwnedHandle::from_raw_handle(in_r as RawHandle),
            File::from_raw_handle(in_w as RawHandle),
            File::from_raw_handle(out_r as RawHandle),
            OwnedHandle::from_raw_handle(out_w as RawHandle),
        );
        let mut hpc: HPCON = 0;
        let hr = (conpty()?.create)(
            COORD { X: cols as i16, Y: rows as i16 },
            in_r.as_raw_handle() as HANDLE,
            out_w.as_raw_handle() as HANDLE,
            0,
            &mut hpc,
        );
        if hr != 0 {
            return Err(io::Error::other(format!("CreatePseudoConsole failed: {hr:#x}")));
        }
        let console = Arc::new(PseudoConsole(std::sync::Mutex::new(Some(hpc as usize))));

        // Everything it starts goes with it: killed when the job's last handle
        // closes (us, or the holder dying). Breakaway lets apc's own core and
        // holders, started from inside, outlive it.
        let job = CreateJobObjectW(null(), null());
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = OwnedHandle::from_raw_handle(job as RawHandle);
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
        check(SetInformationJobObject(
            job.as_raw_handle() as HANDLE,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        ))?;

        let mut n = 0usize;
        InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut n);
        let mut attrs = vec![0u8; n];
        let list = attrs.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;
        check(InitializeProcThreadAttributeList(list, 1, 0, &mut n))?;
        check(UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
            hpc as *const c_void,
            size_of::<HPCON>(),
            null_mut(),
            null(),
        ))?;
        let mut si: STARTUPINFOEXW = zeroed();
        si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        si.lpAttributeList = list;
        // Otherwise it inherits the holder's own stdio and writes there, not
        // into the pseudo console.
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si.StartupInfo.hStdInput = INVALID_HANDLE_VALUE;
        si.StartupInfo.hStdOutput = INVALID_HANDLE_VALUE;
        si.StartupInfo.hStdError = INVALID_HANDLE_VALUE;
        let mut pi: PROCESS_INFORMATION = zeroed();
        let flags = EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED;
        let started = CreateProcessW(
            null(),
            cmd.as_mut_ptr(),
            null(),
            null(),
            0,
            flags,
            block.as_mut_ptr().cast(),
            cwd.as_ptr(),
            &si.StartupInfo,
            &mut pi,
        );
        DeleteProcThreadAttributeList(list);
        check(started)?;
        let handle = OwnedHandle::from_raw_handle(pi.hProcess as RawHandle);
        let thread = OwnedHandle::from_raw_handle(pi.hThread as RawHandle);
        AssignProcessToJobObject(job.as_raw_handle() as HANDLE, handle.as_raw_handle() as HANDLE);
        ResumeThread(thread.as_raw_handle() as HANDLE);
        // The console holds its own ends now.
        drop((in_r, out_w));
        let process = Process { pid: pi.dwProcessId, handle, console: console.clone() };
        Ok((Pty { console, input, output, job, pid: pi.dwProcessId }, process))
    }
}

impl Pty {
    pub fn reader(&self) -> io::Result<File> {
        self.output.try_clone()
    }

    pub fn writer(&self) -> io::Result<File> {
        self.input.try_clone()
    }

    pub fn resize(&self, cols: u16, rows: u16, _pixels: (u16, u16)) {
        if let Some(hpc) = *self.console.0.lock().unwrap_or_else(|p| p.into_inner())
            && let Ok(api) = conpty()
        {
            unsafe { (api.resize)(hpc as HPCON, COORD { X: cols as i16, Y: rows as i16 }) };
        }
    }

    /// No process groups on a pseudo console: a known shell's newest child,
    /// else the terminal's first process.
    pub fn foreground(&self) -> i32 {
        super::windows_foreground::in_front(self.job.as_raw_handle() as HANDLE, self.pid) as i32
    }

    /// The processes of its job, one more than an answer lists at most.
    pub fn members(&self) -> Vec<u32> {
        super::windows_foreground::job_pids(self.job.as_raw_handle() as HANDLE)
    }

    /// Ends the whole job, whatever the signal: Windows has no hangup or terminate to ask with.
    pub fn signal(&self, _pid: u32, _signal: i32) {
        unsafe { TerminateJobObject(self.job.as_raw_handle() as HANDLE, 1) };
    }

    pub fn hang_up(&self, _pid: u32, still_open: bool) {
        if still_open {
            unsafe { TerminateJobObject(self.job.as_raw_handle() as HANDLE, 1) };
        }
    }
}

/// Waits for it to end: (exit code, no signal on Windows). Then closes its
/// console, so its last output arrives and the reader ends.
pub fn wait(child: &mut Process) -> io::Result<(Option<i32>, Option<i32>)> {
    unsafe {
        WaitForSingleObject(child.handle.as_raw_handle() as HANDLE, INFINITE);
        let mut code = 0u32;
        check(GetExitCodeProcess(child.handle.as_raw_handle() as HANDLE, &mut code))?;
        child.console.close();
        Ok((Some(code as i32), None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bare_name_is_never_a_program_of_the_current_folder() {
        let here = std::env::current_exe().unwrap();
        let folder = std::path::absolute(here.parent().unwrap()).unwrap();
        // `cargo test` runs in the folder of the crate, which has this file.
        assert!(Path::new("Cargo.toml").is_file());
        assert_eq!(resolve("Cargo.toml", r";.;C:\nowhere", ".EXE"), None);
        let name = here.file_name().unwrap().to_str().unwrap();
        assert_eq!(resolve(name, &format!(";{}", folder.display()), ".EXE"), Some(folder.join(name)));
        let line = batch_line(Path::new(r"C:\a b\x.cmd"), &[]).unwrap().to_lowercase();
        assert!(line.contains(r#"\system32\cmd.exe" /e:on /v:off /d /c ""c:\a b\x.cmd""#), "{line}");
        assert!(line.starts_with('"') && line[1..].starts_with(|c: char| c.is_ascii_alphabetic()), "{line}");
    }
}
