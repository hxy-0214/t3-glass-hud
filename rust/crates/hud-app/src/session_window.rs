//! 1:1 port of `T3SessionWindow` from `host/T3GlassHud.cs`.
//! Tracks the active T3 Code Desktop (`Chrome_WidgetWin_*` of `T3 Code*.exe`) or Browser tab
//! without relying on the window title containing "T3 Code".

use std::collections::HashSet;
use std::time::{Duration, Instant};

use windows::core::{BOOL, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
    IsWindowVisible,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowKind {
    Other,
    Desktop,
    Browser,
}

pub struct T3SessionWindow {
    selected: HWND,
    selected_pid: u32,
    selected_kind: WindowKind,
    foreground_pid: u32,
    foreground_kind: WindowKind,
    next_scan: Instant,
}

impl Default for T3SessionWindow {
    fn default() -> Self {
        Self::new()
    }
}

impl T3SessionWindow {
    pub fn new() -> Self {
        Self {
            selected: HWND::default(),
            selected_pid: 0,
            selected_kind: WindowKind::Other,
            foreground_pid: 0,
            foreground_kind: WindowKind::Other,
            next_scan: Instant::now() - Duration::from_secs(5),
        }
    }

    pub fn read_caption(&mut self, foreground: HWND) -> String {
        let pid = window_pid(foreground);
        if pid != self.foreground_pid {
            self.foreground_pid = pid;
            self.foreground_kind = process_kind(pid);
        }
        if self.foreground_kind == WindowKind::Browser
            || (self.foreground_kind == WindowKind::Desktop && is_desktop_window(foreground))
        {
            if let Some(caption) = read_title(foreground, self.foreground_kind) {
                self.select(foreground, pid, self.foreground_kind);
                return caption;
            }
        }

        if !self.selected.is_invalid() {
            if window_pid(self.selected) == self.selected_pid {
                return read_title(self.selected, self.selected_kind).unwrap_or_default();
            }
            self.selected = HWND::default();
            self.selected_pid = 0;
            self.selected_kind = WindowKind::Other;
            return String::new();
        }

        let now = Instant::now();
        if now >= self.next_scan {
            self.next_scan = now + Duration::from_secs(1);
            return self.read_single_desktop();
        }
        String::new()
    }

    fn select(&mut self, hwnd: HWND, pid: u32, kind: WindowKind) {
        self.selected = hwnd;
        self.selected_pid = pid;
        self.selected_kind = kind;
    }

    fn read_single_desktop(&mut self) -> String {
        let desktop_pids = collect_desktop_pids();
        if desktop_pids.is_empty() {
            return String::new();
        }

        struct ScanCtx<'a> {
            pids: &'a HashSet<u32>,
            candidate: HWND,
            candidate_pid: u32,
            ambiguous: bool,
        }
        let mut ctx = ScanCtx {
            pids: &desktop_pids,
            candidate: HWND::default(),
            candidate_pid: 0,
            ambiguous: false,
        };

        unsafe extern "system" fn enum_desktop_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let ctx = unsafe { &mut *(lparam.0 as *mut ScanCtx<'_>) };
            if !is_desktop_window(hwnd) {
                return true.into();
            }
            let pid = window_pid(hwnd);
            if !ctx.pids.contains(&pid) || unsafe { GetWindowTextLengthW(hwnd) } == 0 {
                return true.into();
            }
            if !ctx.candidate.is_invalid() {
                ctx.candidate = HWND::default();
                ctx.ambiguous = true;
                return false.into();
            }
            ctx.candidate = hwnd;
            ctx.candidate_pid = pid;
            true.into()
        }

        unsafe {
            let _ = EnumWindows(
                Some(enum_desktop_proc),
                LPARAM((&mut ctx as *mut ScanCtx<'_>) as isize),
            );
        }
        if ctx.ambiguous || ctx.candidate.is_invalid() {
            return String::new();
        }
        self.select(ctx.candidate, ctx.candidate_pid, WindowKind::Desktop);
        read_title(ctx.candidate, WindowKind::Desktop).unwrap_or_default()
    }
}

pub fn classify_process(name: &str) -> WindowKind {
    let trimmed = name.trim();
    let stem = trimmed
        .strip_suffix(".exe")
        .or_else(|| trimmed.strip_suffix(".EXE"))
        .unwrap_or_else(|| {
            if trimmed.len() >= 4 && trimmed[trimmed.len() - 4..].eq_ignore_ascii_case(".exe") {
                &trimmed[..trimmed.len() - 4]
            } else {
                trimmed
            }
        });
    if is_t3_product_exact(stem) {
        return WindowKind::Desktop;
    }
    match stem.to_ascii_lowercase().as_str() {
        "chrome" | "msedge" | "firefox" | "brave" => WindowKind::Browser,
        _ => WindowKind::Other,
    }
}

fn is_t3_product_exact(s: &str) -> bool {
    let low = s.trim().to_ascii_lowercase();
    matches!(
        low.as_str(),
        "t3 code"
            | "t3 code (stable)"
            | "t3 code (beta)"
            | "t3 code (nightly)"
            | "t3 code (alpha)"
            | "t3 code (canary)"
            | "t3 code (insiders)"
            | "t3 code (dev)"
    )
}

fn strip_t3_product_prefix(s: &str) -> Option<&str> {
    let low = s.to_ascii_lowercase();
    for prefix in [
        "t3 code (insiders)",
        "t3 code (nightly)",
        "t3 code (stable)",
        "t3 code (canary)",
        "t3 code (alpha)",
        "t3 code (beta)",
        "t3 code (dev)",
        "t3 code",
    ] {
        if low.starts_with(prefix) {
            return Some(&s[prefix.len()..]);
        }
    }
    None
}

fn is_version_suffix(s: &str) -> bool {
    if s.is_empty() {
        return true;
    }
    // Must begin with whitespace followed by optional 'v' and digits
    let Some(first) = s.chars().next() else {
        return true;
    };
    if !first.is_whitespace() {
        return false;
    }
    let rest = s.trim_start();
    let rest = rest.strip_prefix('v').or_else(|| rest.strip_prefix('V')).unwrap_or(rest);
    let mut chars = rest.chars().peekable();
    if !chars.peek().is_some_and(|c| c.is_ascii_digit()) {
        return false;
    }
    for c in chars {
        if !(c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+')) {
            return false;
        }
    }
    true
}

pub fn is_home_caption(caption: &str) -> bool {
    let trimmed = caption.trim();
    if let Some(rest) = strip_t3_product_prefix(trimmed) {
        return is_version_suffix(rest);
    }
    false
}

fn is_sep_char(c: char) -> bool {
    matches!(c, '-' | '—' | '–' | '·')
}

fn strip_trailing_browser_name(s: &str) -> &str {
    let low = s.to_ascii_lowercase();
    for suffix in [
        "microsoft edge",
        "google chrome",
        "mozilla firefox",
        "brave browser",
        "brave",
    ] {
        if let Some(prefix_len) = low.len().checked_sub(suffix.len()) {
            if low.ends_with(suffix) {
                let before = s[..prefix_len].trim_end();
                if let Some(last) = before.chars().next_back() {
                    if is_sep_char(last) {
                        return before[..before.len() - last.len_utf8()].trim_end();
                    }
                }
            }
        }
    }
    s
}

/// Parses browser window caption like `"proj / thread - T3 Code (Nightly) - Google Chrome"`
/// into `Some("proj / thread")`, `"T3 Code - Microsoft Edge"` into `Some("")`, and non-T3 tabs into `None`.
pub fn read_browser_title(caption: &str) -> Option<String> {
    let base = strip_trailing_browser_name(caption.trim());
    if is_home_caption(base) {
        return Some(String::new());
    }
    // Search for a separator followed by `T3 Code...` + optional version at the end
    for (idx, ch) in base.char_indices() {
        if !is_sep_char(ch) {
            continue;
        }
        let left = base[..idx].trim();
        let right = base[idx + ch.len_utf8()..].trim();
        if is_home_caption(right) {
            return Some(left.to_owned());
        }
    }
    None
}

fn read_title(hwnd: HWND, kind: WindowKind) -> Option<String> {
    let raw = window_text(hwnd);
    let mut caption = raw.trim().to_owned();
    if kind == WindowKind::Browser {
        caption = read_browser_title(&caption)?;
    }
    if is_home_caption(&caption) {
        Some(String::new())
    } else {
        Some(caption)
    }
}

fn window_text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len + 1) as usize];
        let n = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }
}

fn is_desktop_window(hwnd: HWND) -> bool {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    if n <= 0 {
        return false;
    }
    let name = String::from_utf16_lossy(&buf[..n as usize]);
    name.starts_with("Chrome_WidgetWin_")
}

fn window_pid(hwnd: HWND) -> u32 {
    if hwnd.is_invalid() {
        return 0;
    }
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return 0;
        }
        let mut cloaked: i32 = 0;
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut i32 as *mut _,
            std::mem::size_of::<i32>() as u32,
        )
        .is_ok()
            && cloaked != 0
        {
            return 0;
        }
        let mut pid = 0u32;
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        pid
    }
}

fn process_kind(pid: u32) -> WindowKind {
    if pid == 0 {
        return WindowKind::Other;
    }
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return WindowKind::Other;
        };
        let mut buf = [0u16; 512];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok || size == 0 {
            return WindowKind::Other;
        }
        let full = String::from_utf16_lossy(&buf[..size as usize]);
        let name = full.rsplit(['\\', '/']).next().unwrap_or(&full);
        classify_process(name)
    }
}

fn collect_desktop_pids() -> HashSet<u32> {
    let mut pids = HashSet::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return pids;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let exe = String::from_utf16_lossy(&entry.szExeFile[..len]);
                if classify_process(&exe) == WindowKind::Desktop {
                    pids.insert(entry.th32ProcessID);
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    pids
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_desktop_and_browsers() {
        assert_eq!(classify_process("T3 Code.exe"), WindowKind::Desktop);
        assert_eq!(classify_process("T3 Code (Nightly).exe"), WindowKind::Desktop);
        assert_eq!(classify_process("t3 code (beta)"), WindowKind::Desktop);
        assert_eq!(classify_process("msedge.exe"), WindowKind::Browser);
        assert_eq!(classify_process("chrome.exe"), WindowKind::Browser);
        assert_eq!(classify_process("notepad.exe"), WindowKind::Other);
    }

    #[test]
    fn detects_home_and_browser_titles() {
        assert!(is_home_caption("T3 Code (Nightly)"));
        assert!(is_home_caption("T3 Code v0.1.9-nightly+abc"));
        assert!(!is_home_caption("t3-glass-hud / 迁移到 Rust"));

        assert_eq!(
            read_browser_title("t3-glass-hud / 迁移到 Rust - T3 Code (Nightly) - Microsoft Edge"),
            Some("t3-glass-hud / 迁移到 Rust".into())
        );
        assert_eq!(
            read_browser_title("T3 Code - Google Chrome"),
            Some(String::new())
        );
        assert_eq!(read_browser_title("GitHub - Google Chrome"), None);
    }
}
