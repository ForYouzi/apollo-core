//! An elevated core and the programs of its account that aren't: real restricted tokens, as UAC
//! gives a normal program. They need an elevated runner, which CI has.

use super::*;
use apollo_core::platform;
use std::io::ErrorKind::PermissionDenied;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{HANDLE, LocalFree, WAIT_OBJECT_0};
use windows_sys::Win32::Security::Authorization::ConvertStringSidToSidW;
use windows_sys::Win32::Security::*;
use windows_sys::Win32::System::Threading::*;

const SHARE: [&str; 3] = ["server", "start", "--allow-unelevated-clients"];
/// The integrity levels of a browser's sandbox and of a normal program.
const LOW: u32 = 0x1000;
const NORMAL: u32 = 0x2000;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

fn checked(ok: i32, what: &str) {
    assert_ne!(ok, 0, "{what}: {}", std::io::Error::last_os_error());
}

fn own_token() -> OwnedHandle {
    let access = TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT;
    let mut token = null_mut();
    unsafe {
        checked(OpenProcessToken(GetCurrentProcess(), access, &mut token), "OpenProcessToken");
        OwnedHandle::from_raw_handle(token)
    }
}

/// Whether these tests can run. In CI they must.
fn elevated() -> bool {
    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let size = size_of::<TOKEN_ELEVATION>() as u32;
    let token = own_token();
    unsafe {
        let into = (&raw mut elevation).cast();
        checked(GetTokenInformation(token.as_raw_handle(), TokenElevation, into, size, &mut 0), "TokenElevation");
    }
    let elevated = elevation.TokenIsElevated != 0;
    assert!(elevated || std::env::var_os("CI").is_none(), "the CI runner is not elevated: this tested nothing");
    elevated
}

/// This account's token without its administrator rights, at this integrity level.
fn token(level: u32) -> OwnedHandle {
    unsafe {
        let mut token = null_mut();
        let flags = DISABLE_MAX_PRIVILEGE | LUA_TOKEN;
        checked(
            CreateRestrictedToken(own_token().as_raw_handle(), flags, 0, null(), 0, null(), 0, null(), &mut token),
            "CreateRestrictedToken",
        );
        let token = OwnedHandle::from_raw_handle(token);
        let mut sid = null_mut();
        checked(ConvertStringSidToSidW(wide(&format!("S-1-16-{level}")).as_ptr(), &mut sid), "level's SID");
        const SE_GROUP_INTEGRITY: u32 = 0x20;
        let label = TOKEN_MANDATORY_LABEL { Label: SID_AND_ATTRIBUTES { Sid: sid, Attributes: SE_GROUP_INTEGRITY } };
        let size = size_of::<TOKEN_MANDATORY_LABEL>() as u32 + GetLengthSid(sid);
        checked(
            SetTokenInformation(token.as_raw_handle(), TokenIntegrityLevel, (&raw const label).cast(), size),
            "TokenIntegrityLevel",
        );
        LocalFree(sid);
        token
    }
}

/// Opens a pipe as a program at this level would.
fn opens(level: u32, pipe: &Path) -> std::io::Result<()> {
    let token = token(level);
    unsafe { checked(ImpersonateLoggedOnUser(token.as_raw_handle()), "ImpersonateLoggedOnUser") };
    let opened = platform::connect(pipe);
    unsafe { checked(RevertToSelf(), "RevertToSelf") };
    opened.map(drop)
}

fn core_pipe(s: &Session) -> PathBuf {
    let (dir, prefix) = platform::endpoints(&s.root);
    dir.join(format!("{prefix}{}.sock", s.name))
}

fn refused(level: u32, pipe: &Path) {
    let error = opens(level, pipe).expect_err("opened");
    assert_eq!(error.kind(), PermissionDenied, "level {level:#x} at {}: {error}", pipe.display());
}

/// An apc where a normal program of this account may surely run it: the build folder can be stricter.
fn copied(s: &Session) -> PathBuf {
    let exe = s.root.join("apc.exe");
    std::fs::copy(BIN, &exe).unwrap();
    exe
}

/// Runs an apc as a normal program of this account: its exit code and all it wrote.
fn as_normal(s: &Session, exe: &Path, args: &[&str]) -> (u32, String) {
    let out = s.root.join("normal.txt");
    let words: Vec<String> = args.iter().map(|a| format!("\"{a}\"")).collect();
    let line = format!("cmd.exe /d /s /c \"\"{}\" {} > \"{}\" 2>&1\"", exe.display(), words.join(" "), out.display());
    let mut env: std::collections::BTreeMap<String, String> = platform::utf8_vars().collect();
    for (name, value) in cmd(&s.name, &s.root).get_envs() {
        let name = name.to_str().unwrap();
        env.retain(|key, _| !key.eq_ignore_ascii_case(name));
        if let Some(value) = value {
            env.insert(name.into(), value.to_str().unwrap().into());
        }
    }
    let mut block: Vec<u16> = env.iter().flat_map(|(key, value)| wide(&format!("{key}={value}"))).collect();
    block.push(0);
    let token = token(NORMAL);
    let mut code = 0;
    unsafe {
        let startup = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, ..std::mem::zeroed() };
        let mut started: PROCESS_INFORMATION = std::mem::zeroed();
        checked(
            CreateProcessAsUserW(
                token.as_raw_handle(),
                null(),
                wide(&line).as_mut_ptr(),
                null(),
                null(),
                0,
                CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
                block.as_ptr().cast(),
                wide(s.root.to_str().unwrap()).as_ptr(),
                &startup,
                &mut started,
            ),
            "CreateProcessAsUserW",
        );
        let process: HANDLE = started.hProcess;
        let _handles = [OwnedHandle::from_raw_handle(process), OwnedHandle::from_raw_handle(started.hThread)];
        if WaitForSingleObject(process, 60_000) != WAIT_OBJECT_0 {
            TerminateProcess(process, 1);
            panic!("{args:?} as a normal program did not end: {:?}", std::fs::read_to_string(&out));
        }
        checked(GetExitCodeProcess(process, &mut code), "GetExitCodeProcess");
    }
    (code, std::fs::read_to_string(&out).unwrap_or_default())
}

#[test]
fn normal_programs_use_an_elevated_core_only_when_its_start_said_so() {
    if !elevated() {
        return;
    }
    let s = Session::new();
    let pipe = core_pipe(&s);
    let shut = |status: Value| {
        assert!(status.get("unelevated_clients").is_none(), "{status}");
        refused(NORMAL, &pipe);
        refused(LOW, &pipe);
    };
    let plain = s.json(&["server", "start"]);
    let pid = plain["pid"].clone();
    shut(plain);

    // Said to a core that runs already, it changes nothing and says so.
    let out = cmd(&s.name, &s.root).args(SHARE).output().unwrap();
    let error: Value = serde_json::from_slice(&out.stderr).unwrap_or_else(|e| panic!("{e}: {out:?}"));
    assert_eq!(error["error"]["kind"], "refused", "{error}");
    let status = s.json(&["server", "status"]);
    assert_eq!(status["pid"], pid);
    shut(status);
    s.json(&["server", "stop"]);

    let out = cmd(&s.name, &s.root).args(SHARE).output().unwrap();
    let status: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"));
    assert_eq!(status["unelevated_clients"], true);
    let warning = String::from_utf8_lossy(&out.stderr);
    assert!(warning.contains("every program of this account has the rights"), "{warning}");
    opens(NORMAL, &pipe).unwrap();
    refused(LOW, &pipe);
    // Only this session's core: another one beside it stays closed.
    let other = Session::new();
    assert!(other.json(&["server", "start"]).get("unelevated_clients").is_none());
    refused(NORMAL, &core_pipe(&other));
    // SYSTEM and this account, which may read and write but not change who has access.
    let access = pipe_access(&s);
    let account = access.strip_prefix("D:P(A;;FA;;;SY)(A;;0x12019f;;;").and_then(|rest| rest.strip_suffix(')'));
    let account = account.unwrap_or_else(|| panic!("{access}"));
    assert!(!account.contains('(') && !["WD", "AN", "BA", "BU", "AU", "IU"].contains(&account), "{access}");
    // Its holders let nobody new in.
    s.bg(&["ping", "-n", "120", "127.0.0.1"]);
    let holders: Vec<PathBuf> = std::fs::read_dir(r"\\.\pipe\")
        .unwrap()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.to_string_lossy().contains(&format!("{}.sock.h.", s.name)))
        .collect();
    assert!(!holders.is_empty(), "no holder pipe found");
    holders.iter().for_each(|holder| refused(NORMAL, holder));

    s.json(&["server", "stop"]);
    shut(s.json(&["server", "start"]));
}

#[test]
fn restarts_and_updates_keep_normal_programs_in_whoever_asks() {
    if !elevated() {
        return;
    }
    let s = Session::new();
    let exe = installed(&s);
    let new = release(&s.root.join("new"), "new-build");
    let started = apc_at(&s, &exe, &SHARE);
    assert!(started.status.success(), "{}", String::from_utf8_lossy(&started.stderr));
    let t = s.bg(&["ping", "-n", "300", "127.0.0.1"]);
    let program = s.json(&["get", &t])["pid"].clone();
    let mut pid = s.json(&["server", "status"])["pid"].clone();
    let mut kept = |by: &str| {
        let status = s.json(&["server", "status"]);
        assert_ne!(status["pid"], pid, "{by}: not restarted");
        pid = status["pid"].clone();
        assert_eq!(status["unelevated_clients"], true, "{by}: {status}");
        opens(NORMAL, &core_pipe(&s)).unwrap_or_else(|e| panic!("{by}: {e}"));
        refused(LOW, &core_pipe(&s));
        let terminal = s.json(&["get", &t]);
        assert_eq!((&terminal["state"], &terminal["pid"]), (&json!("live"), &program), "{by}: {terminal}");
    };
    s.json(&["server", "restart"]);
    kept("an elevated restart");
    // Over SSH apc may not start an elevated core itself: it waits for the one that comes.
    let out = cmd(&s.name, &s.root).env("SSH_CONNECTION", "a b c d").args(["server", "restart"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    kept("a restart over SSH");
    // A core that a normal program started could not reach the elevated holder of the terminal.
    let (code, out) = as_normal(&s, &exe, &["server", "restart"]);
    assert_eq!(code, 0, "{out}");
    kept("a normal program's restart");
    let (code, out) = as_normal(&s, &exe, &["update", "--from", new.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}");
    assert!(marked(&exe, "new-build"), "{out}");
    kept("a normal program's update");
    // The core that runs now is the new build: to it, the holder of the old one is another.
    let holders = s.json(&["server", "status"])["holders"].clone();
    let old = holders.as_array().unwrap().iter().find(|h| h["terminals"] == 1).unwrap_or_else(|| panic!("{holders}"));
    assert_eq!(old["current"], false, "the old build runs on: {holders}");
}

#[test]
fn a_fresh_restart_by_a_normal_program_ends_its_access_but_no_terminal() {
    if !elevated() {
        return;
    }
    let s = Session::new();
    assert_eq!(s.json(&SHARE)["unelevated_clients"], true);
    let t = s.bg(&["ping", "-n", "300", "127.0.0.1"]);
    let program = s.json(&["get", &t])["pid"].clone();
    let (code, out) = as_normal(&s, &copied(&s), &["server", "restart", "--fresh"]);
    assert_eq!(code, 5, "{out}");
    assert!(out.contains("cannot access its pipe"), "{out}");
    let status = s.json(&["server", "status"]);
    assert!(status.get("unelevated_clients").is_none(), "{status}");
    refused(NORMAL, &core_pipe(&s));
    let terminal = s.json(&["get", &t]);
    assert_eq!((&terminal["state"], &terminal["pid"]), (&json!("live"), &program), "{terminal}");
}

#[test]
fn a_program_that_is_not_elevated_cannot_ask_for_it() {
    if !elevated() {
        return;
    }
    let s = Session::new();
    let (code, out) = as_normal(&s, &copied(&s), &SHARE);
    assert_eq!(code, 2, "{out}");
    assert!(out.contains(r#""kind":"usage""#) && out.contains("isn't elevated"), "{out}");
    assert_ne!(s.out(&["server", "status"]).0, 0, "it left a core");
}
