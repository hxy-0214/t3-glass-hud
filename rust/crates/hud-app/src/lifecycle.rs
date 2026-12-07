//! Per-user T3 Code lifecycle binding (`bind`, `unbind`, `watch-t3`) for the native Rust HUD.
//! Mirrors `t3_lifecycle.py` + `server.py` watcher semantics with zero Python/WebView2 runtime overhead:
//! - Launches the native Rust HUD automatically when T3 Code opens a visible desktop window.
//! - Retires only the watcher-owned HUD instance when all T3 Code instances exit.
//! - Respects manual tray/menu dismissal until T3 Code exits and restarts.
//! - Never adopts or closes a standalone-launched HUD.

use std::collections::HashSet;
use std::ffi::c_void;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use windows::core::{BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, FILETIME, HANDLE, HWND,
    LPARAM, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE,
    REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::System::StationsAndDesktops::{
    GetThreadDesktop, GetUserObjectInformationW, UOI_NAME,
};
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcessId, GetCurrentThreadId, GetProcessTimes, OpenMutexW,
    OpenProcess, QueryFullProcessImageNameW, ReleaseMutex, TerminateProcess,
    WaitForSingleObject, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, SYNCHRONIZATION_ACCESS_RIGHTS,
};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn ProcessIdToSessionId(dwprocessid: u32, psessionid: *mut u32) -> i32;
}
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindow, GetWindowThreadProcessId, IsWindowVisible, PostMessageW,
    GW_OWNER, WM_CLOSE,
};

use crate::session_window::{classify_process, WindowKind};

pub const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
pub const RUN_VALUE: &str = "T3 Glass HUD";
pub const HUD_WINDOW_CLASS: &str = "T3GlassHudNativeRustWindow";

const DETACHED_PROCESS: u32 = 0x0000_0008;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const SYNCHRONIZE_ACCESS: u32 = 0x0010_0000;

/// Uniquely identifies a Windows process instance across PID reuse: `(pid, creation_filetime)`.
pub type ProcessId = (u32, u64);

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingSession {
    pub t3: Vec<ProcessId>,
    pub handled: bool,
    pub hud: Option<ProcessId>,
}

impl BindingSession {
    pub fn t3_set(&self) -> HashSet<ProcessId> {
        self.t3.iter().copied().collect()
    }

    pub fn observe(&mut self, current: &HashSet<ProcessId>) {
        if !self.t3.iter().any(|r| current.contains(r)) {
            self.handled = false;
        }
        let mut sorted: Vec<ProcessId> = current.iter().copied().collect();
        sorted.sort_unstable();
        self.t3 = sorted;
    }

    pub fn read(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    pub fn write(&self, path: &Path) -> Result<(), String> {
        let encoded = serde_json::to_string(self).map_err(|e| e.to_string())?;
        if fs::read_to_string(path).ok().as_deref() == Some(encoded.as_str()) {
            return Ok(());
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let pending = path.with_extension("json.tmp");
        fs::write(&pending, encoded.as_bytes()).map_err(|e| e.to_string())?;
        fs::rename(&pending, path).map_err(|e| e.to_string())
    }
}

pub fn clean_current_exe() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let s = exe.to_string_lossy();
    if let Some(stripped) = s.strip_prefix(r"\\?\") {
        Ok(PathBuf::from(stripped))
    } else {
        Ok(exe)
    }
}

pub fn expected_watch_command(exe: &Path) -> String {
    format!("\"{}\" watch-t3", exe.display())
}

pub fn matches_watch_command(registered: Option<&str>, exe: &Path) -> bool {
    let Some(cmd) = registered else {
        return false;
    };
    let expected = expected_watch_command(exe);
    cmd.trim().to_lowercase() == expected.to_lowercase()
}

pub fn registered_command() -> Option<String> {
    let subkey = to_wide(RUN_KEY);
    let val_name = to_wide(RUN_VALUE);
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_QUERY_VALUE,
            &mut hkey,
        )
        .is_err()
        {
            return None;
        }
        let mut kind = REG_VALUE_TYPE::default();
        let mut bytes: u32 = 0;
        let query_len = RegQueryValueExW(
            hkey,
            PCWSTR(val_name.as_ptr()),
            None,
            Some(&mut kind),
            None,
            Some(&mut bytes),
        );
        if query_len.is_err() || kind != REG_SZ || bytes < 2 {
            let _ = RegCloseKey(hkey);
            return None;
        }
        let mut buf = vec![0u16; (bytes as usize + 1) / 2];
        let mut read_bytes = (buf.len() * 2) as u32;
        let ok = RegQueryValueExW(
            hkey,
            PCWSTR(val_name.as_ptr()),
            None,
            Some(&mut kind),
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut read_bytes),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        if !ok {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

pub fn is_registered_watcher(exe: &Path) -> bool {
    matches_watch_command(registered_command().as_deref(), exe)
}

pub fn bind_watcher(exe: &Path, runtime: &Path) -> Result<String, String> {
    let cmd = expected_watch_command(exe);
    let wcmd = to_wide(&cmd);
    if wcmd.len().saturating_sub(1) > 260 {
        return Err("程序路径超过 Windows 登录启动命令 260 字符的长度限制。".into());
    }
    let subkey = to_wide(RUN_KEY);
    let val_name = to_wide(RUN_VALUE);
    unsafe {
        let mut hkey = HKEY::default();
        let status = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        );
        if status.is_err() {
            return Err(format!("RegCreateKeyExW failed: {:?}", status));
        }
        let bytes = std::slice::from_raw_parts(wcmd.as_ptr() as *const u8, wcmd.len() * 2);
        let res = RegSetValueExW(hkey, PCWSTR(val_name.as_ptr()), Some(0), REG_SZ, Some(bytes));
        let _ = RegCloseKey(hkey);
        if res.is_err() {
            return Err(format!("RegSetValueExW failed: {:?}", res));
        }
    }
    let session = desktop_session(0).unwrap_or(0);
    if !NamedMutex::exists(&watch_mutex_name(session)) && !is_hud_window_running(exe, session) {
        let _guard = StateLock::acquire(session);
        let path = session_file_path(runtime, session);
        if path.is_file() {
            let mut state = BindingSession::read(&path);
            state.handled = false;
            state.hud = None;
            let _ = state.write(&path);
        }
    }
    spawn_detached(exe, &["watch-t3"])?;
    Ok(cmd)
}

pub fn unbind_watcher(runtime: &Path) -> Result<bool, String> {
    let session = desktop_session(0).unwrap_or(0);
    {
        let _guard = StateLock::acquire(session);
        let path = session_file_path(runtime, session);
        if path.is_file() {
            let mut state = BindingSession::read(&path);
            state.hud = None;
            let _ = state.write(&path);
        }
    }
    let subkey = to_wide(RUN_KEY);
    let val_name = to_wide(RUN_VALUE);
    unsafe {
        let mut hkey = HKEY::default();
        let status = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_SET_VALUE,
            &mut hkey,
        );
        if status.is_err() {
            return Ok(false);
        }
        let res = RegDeleteValueW(hkey, PCWSTR(val_name.as_ptr()));
        let _ = RegCloseKey(hkey);
        if res.is_ok() {
            Ok(true)
        } else if res == ERROR_FILE_NOT_FOUND {
            Ok(false)
        } else {
            Err(format!("RegDeleteValueW failed: {:?}", res))
        }
    }
}

pub fn desktop_session(pid: u32) -> Option<u32> {
    let target = if pid == 0 {
        unsafe { GetCurrentProcessId() }
    } else {
        pid
    };
    let mut session = 0u32;
    let ok = unsafe { ProcessIdToSessionId(target, &mut session) != 0 };
    ok.then_some(session)
}

pub fn is_interactive_default_desktop() -> bool {
    unsafe {
        let Ok(hdesk) = GetThreadDesktop(GetCurrentThreadId()) else {
            return false;
        };
        let mut buf = [0u16; 128];
        let mut needed = 0u32;
        let ok = GetUserObjectInformationW(
            HANDLE(hdesk.0),
            UOI_NAME,
            Some(buf.as_mut_ptr() as *mut c_void),
            (buf.len() * 2) as u32,
            Some(&mut needed),
        )
        .is_ok();
        if !ok {
            return false;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let name = String::from_utf16_lossy(&buf[..len]);
        name.trim().eq_ignore_ascii_case("default")
    }
}

pub fn session_file_path(runtime: &Path, session: u32) -> PathBuf {
    runtime.join(format!("rust-t3-session-{session}.json"))
}

pub struct NamedMutex(HANDLE);

impl NamedMutex {
    pub fn acquire_single_instance(name: &str) -> Option<Self> {
        let wname = to_wide(name);
        unsafe {
            let Ok(handle) = CreateMutexW(None, false, PCWSTR(wname.as_ptr())) else {
                return None;
            };
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(handle);
                return None;
            }
            Some(Self(handle))
        }
    }

    pub fn exists(name: &str) -> bool {
        let wname = to_wide(name);
        unsafe {
            match OpenMutexW(
                SYNCHRONIZATION_ACCESS_RIGHTS(SYNCHRONIZE_ACCESS),
                false,
                PCWSTR(wname.as_ptr()),
            ) {
                Ok(handle) => {
                    let _ = CloseHandle(handle);
                    true
                }
                Err(_) => false,
            }
        }
    }
}

impl Drop for NamedMutex {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct StateLock(Option<HANDLE>);

impl StateLock {
    fn acquire(session: u32) -> Self {
        let wname = to_wide(&format!("Local\\T3GlassHudRustState-{session}"));
        unsafe {
            let Ok(handle) = CreateMutexW(None, false, PCWSTR(wname.as_ptr())) else {
                return Self(None);
            };
            let _ = WaitForSingleObject(handle, 5_000);
            Self(Some(handle))
        }
    }
}

impl Drop for StateLock {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            unsafe {
                let _ = ReleaseMutex(h);
                let _ = CloseHandle(h);
            }
        }
    }
}

pub fn hud_window_mutex_name(session: u32) -> String {
    format!("Local\\T3GlassHudRustWindow-{session}")
}

pub fn watch_mutex_name(session: u32) -> String {
    format!("Local\\T3GlassHudRustWatch-{session}")
}

/// Acquire single-instance lock for the HUD window. Returns `None` if another HUD window is running.
pub fn acquire_hud_window_lock() -> Option<NamedMutex> {
    let session = desktop_session(0).unwrap_or(0);
    NamedMutex::acquire_single_instance(&hud_window_mutex_name(session))
}

/// Called when the user launches the HUD standalone (without `--bound`).
/// Promotes any watcher-owned HUD to standalone so exiting T3 won't close it.
pub fn mark_standalone_launch(runtime: &Path) {
    let Ok(exe) = clean_current_exe() else {
        return;
    };
    if !is_registered_watcher(&exe) {
        return;
    }
    let session = desktop_session(0).unwrap_or(0);
    let _guard = StateLock::acquire(session);
    let path = session_file_path(runtime, session);
    let mut state = BindingSession::read(&path);
    let current = t3_instances(&state.t3_set());
    state.observe(&current);
    state.handled = !state.t3.is_empty();
    state.hud = None;
    let _ = state.write(&path);
}

#[derive(Clone, Copy)]
enum ProcessFilter<'a> {
    Any,
    ExactExe(&'a str),
    T3Desktop,
}

fn normalize_path_lower(p: &str) -> String {
    p.strip_prefix(r"\\?\").unwrap_or(p).to_lowercase()
}

fn query_image_path_lower(handle: HANDLE) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut size = buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
        .is_ok()
    };
    if !ok || size == 0 {
        return None;
    }
    let full = String::from_utf16_lossy(&buf[..size as usize]);
    Some(normalize_path_lower(&full))
}

fn identity_from_handle(handle: HANDLE, pid: u32) -> Option<ProcessId> {
    unsafe {
        if WaitForSingleObject(handle, 0) != WAIT_TIMEOUT {
            return None;
        }
        let mut create = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        if GetProcessTimes(handle, &mut create, &mut exit, &mut kernel, &mut user).is_ok() {
            let ft = ((create.dwHighDateTime as u64) << 32) | (create.dwLowDateTime as u64);
            return Some((pid, ft));
        }
        None
    }
}

fn process_identity(pid: u32, filter: ProcessFilter<'_>) -> Option<ProcessId> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let Ok(handle) = OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            pid,
        ) else {
            return None;
        };
        let result = (|| {
            match filter {
                ProcessFilter::Any => {}
                ProcessFilter::ExactExe(expected) => {
                    let actual = query_image_path_lower(handle)?;
                    if actual != expected {
                        return None;
                    }
                }
                ProcessFilter::T3Desktop => {
                    let actual = query_image_path_lower(handle)?;
                    let name = actual.rsplit(['\\', '/']).next().unwrap_or(&actual);
                    if classify_process(name) != WindowKind::Desktop {
                        return None;
                    }
                }
            }
            identity_from_handle(handle, pid)
        })();
        let _ = CloseHandle(handle);
        result
    }
}

fn enum_top_level_windows(visible_only: bool, unowned_only: bool) -> Vec<(HWND, u32)> {
    struct Ctx {
        visible_only: bool,
        unowned_only: bool,
        out: Vec<(HWND, u32)>,
    }
    let mut ctx = Ctx {
        visible_only,
        unowned_only,
        out: Vec::new(),
    };
    unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut Ctx) };
        if ctx.visible_only && !unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return true.into();
        }
        if ctx.unowned_only {
            let owner = unsafe { GetWindow(hwnd, GW_OWNER) };
            if owner.is_ok_and(|h| !h.is_invalid()) {
                return true.into();
            }
        }
        let mut pid = 0u32;
        unsafe {
            let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        }
        if pid != 0 {
            ctx.out.push((hwnd, pid));
        }
        true.into()
    }
    unsafe {
        let _ = EnumWindows(Some(visit), LPARAM((&mut ctx as *mut Ctx) as isize));
    }
    ctx.out
}

/// Admit T3 Code processes with a visible unowned desktop window, then retain them while alive
/// (even when minimized or hidden to tray).
pub fn t3_instances(previous: &HashSet<ProcessId>) -> HashSet<ProcessId> {
    let session = desktop_session(0);
    let mut live: HashSet<ProcessId> = previous
        .iter()
        .copied()
        .filter(|&(pid, ft)| {
            desktop_session(pid) == session && process_identity(pid, ProcessFilter::Any) == Some((pid, ft))
        })
        .collect();
    let live_pids: HashSet<u32> = live.iter().map(|&(pid, _)| pid).collect();
    let mut seen_pids = HashSet::new();
    for (_, pid) in enum_top_level_windows(true, true) {
        if live_pids.contains(&pid) || !seen_pids.insert(pid) {
            continue;
        }
        if desktop_session(pid) != session {
            continue;
        }
        if let Some(id) = process_identity(pid, ProcessFilter::T3Desktop) {
            live.insert(id);
        }
    }
    live
}

fn hud_window_instances(exe: &Path, session: u32) -> Vec<ProcessId> {
    let norm_exe = normalize_path_lower(&exe.to_string_lossy());
    let self_pid = unsafe { GetCurrentProcessId() };
    let mut pids = HashSet::new();
    let mut out = Vec::new();
    for (hwnd, pid) in enum_top_level_windows(false, false) {
        if pid == self_pid || !pids.insert(pid) {
            continue;
        }
        let mut buf = [0u16; 64];
        let n = unsafe { GetClassNameW(hwnd, &mut buf) };
        if n <= 0 {
            continue;
        }
        let cls = String::from_utf16_lossy(&buf[..n as usize]);
        if cls != HUD_WINDOW_CLASS {
            continue;
        }
        if desktop_session(pid) != Some(session) {
            continue;
        }
        if let Some(id) = process_identity(pid, ProcessFilter::ExactExe(&norm_exe)) {
            out.push(id);
        }
    }
    out
}

fn is_hud_window_running(exe: &Path, session: u32) -> bool {
    NamedMutex::exists(&hud_window_mutex_name(session)) || !hud_window_instances(exe, session).is_empty()
}

fn close_hud(exe: &Path, target: ProcessId) -> bool {
    let self_pid = unsafe { GetCurrentProcessId() };
    if target.0 == 0 || target.0 == self_pid {
        return false;
    }
    let norm_exe = normalize_path_lower(&exe.to_string_lossy());
    unsafe {
        let Ok(handle) = OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE,
            false,
            target.0,
        ) else {
            return false;
        };
        let closed = (|| {
            if identity_from_handle(handle, target.0) != Some(target) {
                return false;
            }
            if query_image_path_lower(handle).as_deref() != Some(norm_exe.as_str()) {
                return false;
            }
            let windows: Vec<HWND> = enum_top_level_windows(false, false)
                .into_iter()
                .filter_map(|(hwnd, pid)| (pid == target.0).then_some(hwnd))
                .collect();
            for hwnd in &windows {
                let mut pid = 0u32;
                let _ = GetWindowThreadProcessId(*hwnd, Some(&mut pid));
                if pid == target.0 {
                    let _ = PostMessageW(Some(*hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
            if !windows.is_empty() && WaitForSingleObject(handle, 1_500) == WAIT_OBJECT_0 {
                return true;
            }
            if TerminateProcess(handle, 0).is_ok() {
                return WaitForSingleObject(handle, 1_500) == WAIT_OBJECT_0;
            }
            WaitForSingleObject(handle, 0) == WAIT_OBJECT_0
        })();
        let _ = CloseHandle(handle);
        closed
    }
}

fn spawn_detached(exe: &Path, args: &[&str]) -> Result<u32, String> {
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(DETACHED_PROCESS | CREATE_NO_WINDOW);
    if let Some(dir) = exe.parent() {
        cmd.current_dir(dir);
    }
    let child = cmd.spawn().map_err(|e| e.to_string())?;
    Ok(child.id())
}

fn binding_tick_with<FIsRunning, FLaunch, FRetire>(
    state: &mut BindingSession,
    current_t3: &HashSet<ProcessId>,
    is_hud_running: FIsRunning,
    launch_bound: FLaunch,
    retire_hud: FRetire,
) where
    FIsRunning: FnOnce() -> bool,
    FLaunch: FnOnce() -> Option<ProcessId>,
    FRetire: FnOnce(ProcessId) -> bool,
{
    state.observe(current_t3);
    if state.t3.is_empty() {
        if let Some(hud_ref) = state.hud {
            let _ = retire_hud(hud_ref);
            state.hud = None;
        }
    } else if !state.handled {
        if is_hud_running() {
            state.handled = true;
        } else if let Some(hud_ref) = launch_bound() {
            state.hud = Some(hud_ref);
            state.handled = true;
        }
    }
}

pub fn run_watch_t3(runtime: &Path) -> Result<(), String> {
    if !is_interactive_default_desktop() {
        return Ok(());
    }
    let exe = clean_current_exe()?;
    let norm_exe = normalize_path_lower(&exe.to_string_lossy());
    let session = desktop_session(0).unwrap_or(0);
    let Some(_watch_guard) = NamedMutex::acquire_single_instance(&watch_mutex_name(session)) else {
        return Ok(());
    };
    let state_path = session_file_path(runtime, session);
    loop {
        let should_continue = {
            let _guard = StateLock::acquire(session);
            if !is_registered_watcher(&exe) {
                false
            } else {
                let mut state = BindingSession::read(&state_path);
                let current_t3 = t3_instances(&state.t3_set());
                binding_tick_with(
                    &mut state,
                    &current_t3,
                    || is_hud_window_running(&exe, session),
                    || {
                        spawn_detached(&exe, &["--bound"])
                            .ok()
                            .and_then(|pid| process_identity(pid, ProcessFilter::ExactExe(&norm_exe)))
                    },
                    |hud_ref| close_hud(&exe, hud_ref),
                );
                let _ = state.write(&state_path);
                true
            }
        };
        if !should_continue {
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn fast_restart_and_reused_pid_start_new_period() {
        let mut state = BindingSession {
            t3: vec![(10, 100), (20, 200)],
            handled: true,
            hud: None,
        };
        state.observe(&HashSet::from([(20, 200), (10, 101)]));
        assert!(state.handled);
        state.observe(&HashSet::from([(10, 102)]));
        assert!(!state.handled);
    }

    #[test]
    fn tray_close_suppresses_period_and_restart_rearms() {
        let mut state = BindingSession::default();
        let launches = Cell::new(0usize);
        let samples = [
            HashSet::from([(10, 100)]),
            HashSet::from([(10, 100), (20, 200)]),
            HashSet::from([(20, 200)]),
            HashSet::from([(20, 201)]),
        ];
        for s in &samples[..3] {
            binding_tick_with(
                &mut state,
                s,
                || false,
                || {
                    launches.set(launches.get() + 1);
                    Some((30, 300))
                },
                |_| true,
            );
        }
        assert_eq!(launches.get(), 1);
        assert!(state.handled);
        binding_tick_with(
            &mut state,
            &samples[3],
            || false,
            || {
                launches.set(launches.get() + 1);
                Some((31, 301))
            },
            |_| true,
        );
        assert_eq!(launches.get(), 2);
    }

    #[test]
    fn existing_standalone_hud_is_not_adopted_or_closed() {
        let mut state = BindingSession::default();
        let launched = Cell::new(false);
        let retired = Cell::new(false);
        binding_tick_with(
            &mut state,
            &HashSet::from([(10, 100)]),
            || true,
            || {
                launched.set(true);
                Some((30, 300))
            },
            |_| {
                retired.set(true);
                true
            },
        );
        assert!(state.handled);
        assert_eq!(state.hud, None);
        binding_tick_with(
            &mut state,
            &HashSet::new(),
            || true,
            || {
                launched.set(true);
                Some((30, 300))
            },
            |_| {
                retired.set(true);
                true
            },
        );
        assert!(!launched.get());
        assert!(!retired.get());
        assert_eq!(state, BindingSession::default());
    }

    #[test]
    fn retirement_closes_owned_hud_when_all_t3_exit() {
        let mut state = BindingSession {
            t3: vec![(10, 100)],
            handled: true,
            hud: Some((30, 300)),
        };
        let retired = Cell::new(None);
        binding_tick_with(
            &mut state,
            &HashSet::new(),
            || false,
            || None,
            |hud| {
                retired.set(Some(hud));
                true
            },
        );
        assert_eq!(retired.get(), Some((30, 300)));
        assert_eq!(state, BindingSession::default());
    }

    #[test]
    fn session_file_roundtrip_and_overwrite() {
        let dir = std::env::temp_dir().join(format!("t3-hud-lifecycle-test-{}", unsafe {
            GetCurrentProcessId()
        }));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("rust-t3-session-1.json");
        let s1 = BindingSession {
            t3: vec![(10, 100)],
            handled: true,
            hud: Some((30, 300)),
        };
        s1.write(&path).expect("write s1");
        assert_eq!(BindingSession::read(&path), s1);

        let s2 = BindingSession {
            t3: vec![],
            handled: false,
            hud: None,
        };
        s2.write(&path).expect("overwrite s2");
        assert_eq!(BindingSession::read(&path), s2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn watch_command_matching_is_case_insensitive() {
        let exe = Path::new(r"C:\Users\lenovo\.t3-glass-hud\bin\t3-glass-hud.exe");
        let cmd = expected_watch_command(exe);
        assert_eq!(
            cmd,
            r#""C:\Users\lenovo\.t3-glass-hud\bin\t3-glass-hud.exe" watch-t3"#
        );
        assert!(matches_watch_command(Some(&cmd.to_uppercase()), exe));
        assert!(!matches_watch_command(
            Some(r#""C:\Users\lenovo\.t3-glass-hud\bin\t3-glass-hud.exe""#),
            exe
        ));
        assert!(!matches_watch_command(None, exe));
    }

    #[test]
    fn win32_session_identity_and_mutex_work() {
        let session = desktop_session(0).expect("desktop_session(0)");
        let exe = clean_current_exe().expect("clean_current_exe");
        let norm = normalize_path_lower(&exe.to_string_lossy());
        let pid = unsafe { GetCurrentProcessId() };
        let id = process_identity(pid, ProcessFilter::ExactExe(&norm))
            .expect("process_identity for self");
        assert_eq!(id.0, pid);
        assert!(id.1 > 0);

        let name = format!("Local\\T3GlassHudRustTest-{session}-{pid}");
        assert!(!NamedMutex::exists(&name));
        let guard = NamedMutex::acquire_single_instance(&name).expect("first acquire");
        assert!(NamedMutex::exists(&name));
        assert!(NamedMutex::acquire_single_instance(&name).is_none());
        drop(guard);
        assert!(!NamedMutex::exists(&name));
        let _guard2 = NamedMutex::acquire_single_instance(&name).expect("re-acquire after drop");
    }
}
