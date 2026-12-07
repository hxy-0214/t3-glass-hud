#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![allow(unsafe_op_in_unsafe_fn)]

mod backdrop;
mod lifecycle;
mod renderer;
mod session_window;

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::{Duration, Instant};

use hud_core::geometry::{evaluate_morph, MorphPose};
use hud_core::source::ExplicitTarget;
use hud_core::state::{resolve_palette, ActivityState, AtmosphereState};
use hud_telemetry::connect::{read_connect_source, set_connect_source, ConnectClient};
use hud_telemetry::local::{codex_home, runtime_root, t3_home, HudSettings, LocalTelemetryReader, QuotaEntry, WeeklySnapshot};
use hud_telemetry::{diagnose_status, HudSnapshot, TelemetryEngine};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, VK_ESCAPE,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetForegroundWindow, GetMessageW, GetWindowRect, LoadCursorW,
    LoadIconW, MessageBoxW, PeekMessageW, PostMessageW, PostQuitMessage, RegisterClassW,
    SetForegroundWindow, SetTimer, SetWindowPos, TrackPopupMenu, TranslateMessage,
    EVENT_OBJECT_NAMECHANGE, EVENT_SYSTEM_FOREGROUND, HWND_TOPMOST, IDC_ARROW, IDI_APPLICATION,
    MB_ICONERROR, MB_OK, MF_CHECKED, MF_SEPARATOR, MF_STRING, MSG, PM_REMOVE, SWP_NOACTIVATE,
    SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, TPM_BOTTOMALIGN, TPM_RIGHTALIGN,
    WINEVENT_OUTOFCONTEXT, WM_APP, WM_COMMAND, WM_DESTROY, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_RBUTTONUP, WM_TIMER, WNDCLASSW,
    WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::backdrop::GlassBackdrop;
use crate::renderer::{HudRenderer, MARGIN_DIP, PANEL_H_DIP, PANEL_W_DIP};
use crate::session_window::T3SessionWindow;

const WM_TELEMETRY_READY: u32 = WM_APP + 1;
const WM_TRAY_ICON: u32 = WM_APP + 2;
const WM_CAPTION_CHANGED: u32 = WM_APP + 3;
const CMD_RESET_POS: usize = 1001;
const CMD_EXIT_HUD: usize = 1002;
const CMD_SOURCE_AUTO: usize = 1010;
const CMD_SOURCE_LOCAL: usize = 1011;
const CMD_SOURCE_REMOTE: usize = 1012;
const ANIM_TIMER_ID: usize = 1;

static GLOBAL_HWND: AtomicIsize = AtomicIsize::new(0);

struct AppState {
    hwnd: HWND,
    renderer: HudRenderer,
    backdrop: GlassBackdrop,
    engine: TelemetryEngine,
    session_window: T3SessionWindow,
    last_caption_poll: Instant,
    settings: HudSettings,
    expanded: bool,
    morphing: bool,
    morph_start_x: f64,
    morph_start_y: f64,
    morph_started_at: Instant,
    pose: MorphPose,
    orbit_phase: f32,
    breath_phase: f32,
    last_frame_at: Instant,
    dragging: bool,
    drag_moved: bool,
    drag_start_cursor: POINT,
    drag_start_win: POINT,
    last_clip_key: (i32, i32, i32, i32),
}

thread_local! {
    static APP: RefCell<Option<AppState>> = const { RefCell::new(None) };
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("bench") => {
            run_bench();
            return;
        }
        Some("screenshot") => {
            let out = args.get(1).map(String::as_str).unwrap_or("hud-preview.png");
            let state = args.get(2).map(String::as_str).unwrap_or("streaming");
            run_screenshot(out, state);
            return;
        }
        Some("bind") => {
            let res = lifecycle::clean_current_exe()
                .and_then(|exe| lifecycle::bind_watcher(&exe, &runtime_root()));
            match res {
                Ok(cmd) => {
                    println!("已绑定原生 Rust T3 Glass HUD（随 T3 Code 启动/退出）：{cmd}");
                }
                Err(e) => {
                    eprintln!("bind failed: {e}");
                    std::process::exit(1);
                }
            }
            return;
        }
        Some("unbind") => {
            match lifecycle::unbind_watcher(&runtime_root()) {
                Ok(true) => println!("已移除当前用户的 T3 Glass HUD 启动绑定。"),
                Ok(false) => println!("当前用户未设置 T3 Glass HUD 启动绑定。"),
                Err(e) => {
                    eprintln!("unbind failed: {e}");
                    std::process::exit(1);
                }
            }
            return;
        }
        Some("watch-t3") => {
            install_panic_logger();
            if let Err(e) = lifecycle::run_watch_t3(&runtime_root()) {
                append_runtime_log(&format!("watch-t3 error: {e}"));
                eprintln!("watch-t3 failed: {e}");
                std::process::exit(1);
            }
            return;
        }
        Some("status") => {
            print_status(&args[1..]);
            return;
        }
        Some("--help" | "-h") => {
            println!("t3-glass-hud (Native Rust + Lean 4 Verified)");
            println!("  (no args)   Launch floating Liquid Glass HUD (supports --env <id> --thread <id>)");
            println!("  bench       Run live memory, SQLite WAL, and GPU frame benchmarks");
            println!("  bind        Bind HUD to start and exit automatically with T3 Code");
            println!("  unbind      Remove T3 Code startup binding");
            println!("  watch-t3    Run the background T3 Code lifecycle watcher");
            println!("  status      Print live source-resolver, local/remote telemetry & memory diagnostics");
            return;
        }
        _ => {}
    }

    let bound_launch = args.iter().any(|a| a == "--bound");
    let explicit = parse_explicit_args(&args);
    install_panic_logger();
    if !bound_launch {
        lifecycle::mark_standalone_launch(&runtime_root());
    }
    let Some(_hud_lock) = lifecycle::acquire_hud_window_lock() else {
        return;
    };
    if let Err(e) = run_hud_window(explicit) {
        let msg = format!("T3 Glass HUD 启动失败：{e}");
        append_runtime_log(&msg);
        eprintln!("{msg}");
        unsafe {
            let wmsg = to_wide(&msg);
            let wtitle = to_wide("T3 Glass HUD");
            let _ = MessageBoxW(
                None,
                PCWSTR(wmsg.as_ptr()),
                PCWSTR(wtitle.as_ptr()),
                MB_OK | MB_ICONERROR,
            );
        }
        std::process::exit(1);
    }
}

fn append_runtime_log(line: &str) {
    let dir = runtime_root();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("rust-hud.log");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        use std::io::Write;
        let _ = writeln!(f, "{line}");
    }
}

fn install_panic_logger() {
    std::panic::set_hook(Box::new(|info| {
        append_runtime_log(&format!("PANIC: {info}"));
    }));
}

fn parse_explicit_args(args: &[String]) -> Option<ExplicitTarget> {
    let mut env_id: Option<String> = None;
    let mut thread_id: Option<String> = None;
    let mut i = 0;
    while i + 1 < args.len() {
        match args[i].as_str() {
            "--env" => {
                env_id = Some(args[i + 1].clone());
                i += 2;
            }
            "--thread" => {
                thread_id = Some(args[i + 1].clone());
                i += 2;
            }
            _ => i += 1,
        }
    }
    match (env_id, thread_id) {
        (Some(e), Some(t)) if !e.is_empty() && !t.is_empty() => Some(ExplicitTarget {
            env_id: e,
            thread_id: t,
        }),
        _ => None,
    }
}

fn read_process_memory_mib() -> (f64, f64) {
    let mut pmc = PROCESS_MEMORY_COUNTERS_EX::default();
    pmc.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    unsafe {
        let _ = GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX) as *mut _,
            pmc.cb,
        );
    }
    let ws = pmc.WorkingSetSize as f64 / (1024.0 * 1024.0);
    let pm = pmc.PrivateUsage as f64 / (1024.0 * 1024.0);
    (ws, pm)
}

fn run_bench() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let (ws0, pm0) = read_process_memory_mib();
    println!("=== T3 Glass HUD Native Rust Benchmark ===");
    println!("PID={} Baseline (before GPU init): WS={ws0:.2} MiB, Private={pm0:.2} MiB", unsafe {
        GetCurrentProcessId()
    });

    // 1. Local SQLite WAL latency
    let mut reader = LocalTelemetryReader::new(t3_home(), codex_home());
    let settings = HudSettings::load(&runtime_root());
    let _ = reader.caption_threads("t3-glass-hud");
    let mut sql_us = Vec::with_capacity(200);
    for _ in 0..200 {
        let t0 = Instant::now();
        let _ = reader.caption_threads("t3-glass-hud");
        let _ = reader.read_thread("t3-glass-hud", None, &settings);
        sql_us.push(t0.elapsed().as_micros());
    }
    sql_us.sort_unstable();
    println!(
        "Local SQLite WAL read (200 runs): P50={} us ({:.3} ms), P95={} us ({:.3} ms), P99={} us ({:.3} ms)",
        sql_us[100],
        sql_us[100] as f64 / 1000.0,
        sql_us[190],
        sql_us[190] as f64 / 1000.0,
        sql_us[198],
        sql_us[198] as f64 / 1000.0
    );

    // 2. DPAPI + ConnectClient decrypt check
    let connect_path = runtime_root().join("t3-connect.json");
    if connect_path.is_file() {
        let t0 = Instant::now();
        match ConnectClient::from_file(&connect_path) {
            Ok(c) => println!(
                "T3 Connect DPAPI+PKCS8 init: {:.2} ms (origin={}, env={})",
                t0.elapsed().as_secs_f64() * 1000.0,
                c.file.origin,
                c.file.environment_id
            ),
            Err(e) => println!("T3 Connect init warning: {e}"),
        }
    }

    // 3. Hardware D3D11 + HLSL + D2D + DirectWrite frame render benchmark (expanded streaming state!)
    let mut renderer = HudRenderer::new(1.5).expect("HudRenderer::new failed");
    let demo_snap = HudSnapshot {
        atmosphere: AtmosphereState::Streaming,
        model_display: "Gemini 4 Neon".into(),
        effort: Some("High".into()),
        used_tokens: Some(128_400),
        max_tokens: Some(1_000_000),
        used_pct_x10: Some(128),
        cached_pct_x10: Some(740),
        is_generating: true,
        is_live_rate: true,
        activity_state: ActivityState::Streaming,
        tok_per_sec_x10: Some(864),
        peak_tps_x10: Some(1123),
        avg_tps_x10: Some(742),
        total_output_tokens: Some(4820),
        spark_history: vec![42.0, 58.5, 71.2, 65.0, 88.4, 112.3, 95.1, 86.4],
        weekly: WeeklySnapshot {
            codex: Some(QuotaEntry {
                id: "codex-weekly".into(),
                label: "Codex".into(),
                remaining_pct_x10: 680,
                reset_epoch_ms: None,
                reset_human: String::new(),
            }),
            codex_hint: String::new(),
            antigravity_groups: vec![
                QuotaEntry {
                    id: "gemini-weekly".into(),
                    label: "Gemini".into(),
                    remaining_pct_x10: 120, // Low quota <= 15% warning
                    reset_epoch_ms: None,
                    reset_human: String::new(),
                },
                QuotaEntry {
                    id: "3p-weekly".into(),
                    label: "Claude/GPT".into(),
                    remaining_pct_x10: 840,
                    reset_epoch_ms: None,
                    reset_human: String::new(),
                },
            ],
            antigravity_state: "ready".into(),
            antigravity_source: "Antigravity CLI".into(),
        },
        warn_usage_pct: 80,
        ..HudSnapshot::default()
    };
    let expanded_pose = evaluate_morph(0.0, 0.0, true, 330.0);
    // Warm up GPU pipelines
    for i in 0..10 {
        renderer
            .render_frame(&demo_snap, expanded_pose, true, (i as f32) * 0.05, 0.3, false)
            .expect("warmup render_frame");
    }
    let mut frame_us = Vec::with_capacity(200);
    for i in 0..200 {
        let t0 = Instant::now();
        renderer
            .render_frame(
                &demo_snap,
                expanded_pose,
                true,
                ((i as f32) * 0.01) % 1.0,
                ((i as f32) * 0.015) % 1.0,
                false,
            )
            .expect("render_frame");
        frame_us.push(t0.elapsed().as_micros());
    }
    frame_us.sort_unstable();
    let (ws1, pm1) = read_process_memory_mib();
    println!(
        "D3D11 HLSL + D2D + DirectWrite full expanded frame (200 runs, 1.5x DPI): P50={} us ({:.3} ms), P95={} us ({:.3} ms), P99={} us ({:.3} ms)",
        frame_us[100],
        frame_us[100] as f64 / 1000.0,
        frame_us[190],
        frame_us[190] as f64 / 1000.0,
        frame_us[198],
        frame_us[198] as f64 / 1000.0
    );
    println!("After full D3D11+D2D+DirectWrite+SQLite+DPAPI init: WS={ws1:.2} MiB, Private={pm1:.2} MiB");
}

fn run_screenshot(out_path: &str, state_name: &str) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let snap = if state_name == "astra-max" {
        HudSnapshot {
            seq: 1,
            atmosphere: AtmosphereState::Thinking,
            model_display: "GPT-6.2-Astra".into(),
            effort: Some("Max".into()),
            used_tokens: Some(294_500),
            max_tokens: Some(475_000),
            used_pct_x10: Some(620),
            cached_pct_x10: Some(920),
            is_generating: true,
            is_live_rate: false,
            activity_state: ActivityState::Reasoning,
            tok_per_sec_x10: Some(168),
            peak_tps_x10: Some(312),
            avg_tps_x10: Some(173),
            total_output_tokens: Some(24_000),
            spark_history: vec![12.0, 14.0, 16.0, 19.0, 18.0, 22.0, 26.0, 31.2, 24.0, 16.8],
            weekly: WeeklySnapshot {
                codex: Some(QuotaEntry {
                    id: "codex-weekly".into(),
                    label: "Codex".into(),
                    remaining_pct_x10: 780,
                    reset_epoch_ms: None,
                    reset_human: String::new(),
                }),
                codex_hint: String::new(),
                antigravity_groups: vec![
                    QuotaEntry {
                        id: "gemini-weekly".into(),
                        label: "Gemini".into(),
                        remaining_pct_x10: 950,
                        reset_epoch_ms: None,
                        reset_human: String::new(),
                    },
                    QuotaEntry {
                        id: "3p-weekly".into(),
                        label: "Claude/GPT".into(),
                        remaining_pct_x10: 830,
                        reset_epoch_ms: None,
                        reset_human: String::new(),
                    },
                ],
                antigravity_state: "ready".into(),
                antigravity_source: "Antigravity CLI".into(),
            },
            warn_usage_pct: 80,
            ..HudSnapshot::default()
        }
    } else if state_name == "standby" {
        HudSnapshot {
            seq: 1,
            atmosphere: AtmosphereState::Standby,
            model_display: "等待当前对话".into(),
            weekly: WeeklySnapshot {
                codex: Some(QuotaEntry {
                    id: "codex-weekly".into(),
                    label: "Codex".into(),
                    remaining_pct_x10: 840,
                    reset_epoch_ms: None,
                    reset_human: String::new(),
                }),
                codex_hint: String::new(),
                antigravity_groups: vec![
                    QuotaEntry {
                        id: "gemini-weekly".into(),
                        label: "Gemini".into(),
                        remaining_pct_x10: 684,
                        reset_epoch_ms: None,
                        reset_human: String::new(),
                    },
                    QuotaEntry {
                        id: "3p-weekly".into(),
                        label: "Claude/GPT".into(),
                        remaining_pct_x10: 751,
                        reset_epoch_ms: None,
                        reset_human: String::new(),
                    },
                ],
                antigravity_state: "ready".into(),
                antigravity_source: "Antigravity CLI".into(),
            },
            ..HudSnapshot::default()
        }
    } else {
        let (atm, act, pct, is_gen, live) = match state_name {
            "idle" => (AtmosphereState::Idle, ActivityState::Idle, Some(360), false, false),
            "thinking" => (AtmosphereState::Thinking, ActivityState::Reasoning, Some(520), true, false),
            "warning" => (AtmosphereState::Warning, ActivityState::Streaming, Some(840), true, true),
            "critical" => (AtmosphereState::Critical, ActivityState::Streaming, Some(950), true, true),
            _ => (AtmosphereState::Streaming, ActivityState::Streaming, Some(420), true, true),
        };
        HudSnapshot {
            seq: 1,
            atmosphere: atm,
            model_display: "Gemini 4 Neon".into(),
            effort: Some("High".into()),
            used_tokens: Some(420_000),
            max_tokens: Some(1_000_000),
            used_pct_x10: pct,
            cached_pct_x10: Some(740),
            is_generating: is_gen,
            is_live_rate: live,
            activity_state: act,
            tok_per_sec_x10: Some(864),
            peak_tps_x10: Some(1123),
            avg_tps_x10: Some(742),
            total_output_tokens: Some(4820),
            spark_history: vec![42.0, 58.5, 71.2, 65.0, 88.4, 112.3, 95.1, 86.4],
            weekly: WeeklySnapshot {
                codex: Some(QuotaEntry {
                    id: "codex-weekly".into(),
                    label: "Codex".into(),
                    remaining_pct_x10: 680,
                    reset_epoch_ms: None,
                    reset_human: String::new(),
                }),
                codex_hint: String::new(),
                antigravity_groups: vec![
                    QuotaEntry {
                        id: "gemini-weekly".into(),
                        label: "Gemini".into(),
                        remaining_pct_x10: 120,
                        reset_epoch_ms: None,
                        reset_human: String::new(),
                    },
                    QuotaEntry {
                        id: "3p-weekly".into(),
                        label: "Claude/GPT".into(),
                        remaining_pct_x10: 840,
                        reset_epoch_ms: None,
                        reset_human: String::new(),
                    },
                ],
                antigravity_state: "ready".into(),
                antigravity_source: "Antigravity CLI".into(),
            },
            warn_usage_pct: 80,
            ..HudSnapshot::default()
        }
    };
    let mut renderer = HudRenderer::new(2.0).expect("HudRenderer::new(2.0)");
    let pose = evaluate_morph(0.0, 0.0, true, 330.0);
    renderer
        .render_frame(&snap, pose, true, 0.14, 0.25, false)
        .expect("render_frame");
    renderer
        .save_backbuffer_png(std::path::Path::new(out_path))
        .expect("save_backbuffer_png");
    println!("Saved screenshot to {out_path} ({state_name})");
}

fn print_status(args: &[String]) {
    let (ws, pm) = read_process_memory_mib();
    println!("Memory: WS={ws:.2} MiB, Private={pm:.2} MiB");
    println!("Startup Binding: {:?}", lifecycle::registered_command());
    let explicit = parse_explicit_args(args);
    let mut cli_caption: Option<String> = None;
    let mut i = 0;
    while i + 1 < args.len() {
        if args[i] == "--caption" {
            cli_caption = Some(args[i + 1].clone());
            i += 2;
        } else {
            i += 1;
        }
    }
    let cap = cli_caption.unwrap_or_else(|| {
        let mut session = T3SessionWindow::new();
        session.read_caption(unsafe { GetForegroundWindow() })
    });
    let diag = diagnose_status(&cap, explicit.as_ref());
    println!(
        "Local Env ID: {:?}, Peer Env ID: {:?}, Policy: {:?}",
        diag.local_env_id, diag.peer_env_id, diag.policy
    );
    if let Some(ref err) = diag.db_error {
        println!("Local DB Warning: {err}");
    }
    println!(
        "Weekly Quotas: Codex={:?}%, Antigravity={:?}",
        diag.weekly
            .codex
            .as_ref()
            .map(|q| q.remaining_pct_x10 as f64 / 10.0),
        diag.weekly
            .antigravity_groups
            .iter()
            .map(|g| format!("{}={:.1}%", g.label, g.remaining_pct_x10 as f64 / 10.0))
            .collect::<Vec<_>>()
    );
    println!(
        "Caption: {:?}, Local Matches: {:?}, Remote State: {}, Resolution: {:?}",
        cap, diag.local_matches, diag.remote_state, diag.resolution
    );
    if let Some(summary) = diag.active_summary {
        println!("Active Thread: {summary}");
    }
}

fn run_hud_window(explicit: Option<ExplicitTarget>) -> windows::core::Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let hinst = unsafe { GetModuleHandleW(None)? };
    let class_name = to_wide(lifecycle::HUD_WINDOW_CLASS);
    let wc = WNDCLASSW {
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinst.into(),
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&wc);
    }

    let ex_style = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP;
    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            PCWSTR(class_name.as_ptr()),
            PCWSTR(to_wide("T3 Glass HUD").as_ptr()),
            WS_POPUP,
            100,
            100,
            400,
            240,
            None,
            None,
            Some(hinst.into()),
            None,
        )?
    };
    GLOBAL_HWND.store(hwnd.0 as isize, Ordering::SeqCst);

    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as f32;
    let dpi_scale = dpi / 96.0;
    let renderer = HudRenderer::new(dpi_scale)?;
    let backdrop = GlassBackdrop::attach(
        hwnd,
        &renderer.d2d_factory,
        &renderer.swap_chain,
        renderer.px_w as f32,
        renderer.px_h as f32,
    )?;

    let settings = HudSettings::load(&runtime_root());
    position_window_from_settings(hwnd, &settings, renderer.px_w as i32, renderer.px_h as i32, dpi_scale);

    let engine = TelemetryEngine::start(move || {
        let raw = GLOBAL_HWND.load(Ordering::Relaxed);
        if raw != 0 {
            unsafe {
                let _ = PostMessageW(Some(HWND(raw as *mut c_void)), WM_TELEMETRY_READY, WPARAM(0), LPARAM(0));
            }
        }
    });
    if explicit.is_some() {
        engine.set_explicit(explicit);
    }
    let mut session_window = T3SessionWindow::new();
    let initial_cap = session_window.read_caption(unsafe { GetForegroundWindow() });
    if !initial_cap.is_empty() {
        engine.set_caption(initial_cap);
    }

    let init_pose = evaluate_morph(0.0, 0.0, false, 250.0);
    let init_clip_x = MARGIN_DIP + (PANEL_W_DIP - init_pose.width);
    let init_clip_y = MARGIN_DIP + (PANEL_H_DIP - init_pose.height);
    backdrop.update_clip(
        hwnd,
        &renderer.d2d_factory,
        init_clip_x,
        init_clip_y,
        init_pose.width,
        init_pose.height,
        init_pose.radius,
        init_pose.smoothing,
        dpi_scale as f64,
    );

    let mut state = AppState {
        hwnd,
        renderer,
        backdrop,
        engine,
        session_window,
        last_caption_poll: Instant::now(),
        settings,
        expanded: false,
        morphing: false,
        morph_start_x: 0.0,
        morph_start_y: 0.0,
        morph_started_at: Instant::now(),
        pose: init_pose,
        orbit_phase: 0.32,
        breath_phase: 0.72,
        last_frame_at: Instant::now(),
        dragging: false,
        drag_moved: false,
        drag_start_cursor: POINT::default(),
        drag_start_win: POINT::default(),
        last_clip_key: (-1, -1, -1, -1),
    };
    let snap = state.engine.latest();
    let _ = state.renderer.render_frame(&snap, state.pose, false, state.orbit_phase, state.breath_phase, true);
    state.backdrop.commit();

    APP.with(|cell| *cell.borrow_mut() = Some(state));

    add_tray_icon(hwnd);
    let hook1 = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(win_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    };
    let hook2 = unsafe {
        SetWinEventHook(
            EVENT_OBJECT_NAMECHANGE,
            EVENT_OBJECT_NAMECHANGE,
            None,
            Some(win_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    };

    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            swp_nomove_flags() | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        // 16 ms (~60-120 Hz) lightweight frame tick; pauses work when standby/static
        SetTimer(Some(hwnd), ANIM_TIMER_ID, 12, None);
    }

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == windows::Win32::UI::WindowsAndMessaging::WM_QUIT {
                    break;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if !hook1.is_invalid() {
            let _ = UnhookWinEvent(hook1);
        }
        if !hook2.is_invalid() {
            let _ = UnhookWinEvent(hook2);
        }
    }
    remove_tray_icon(hwnd);
    APP.with(|cell| *cell.borrow_mut() = None);
    GLOBAL_HWND.store(0, Ordering::SeqCst);
    Ok(())
}

fn swp_nomove_flags() -> windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS {
    windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    _hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    // Only react to top-level window title changes (OBJID_WINDOW=0, CHILDID_SELF=0)
    // to prevent child-element accessibility events from flooding the HUD message queue.
    if event == EVENT_OBJECT_NAMECHANGE && (id_object != 0 || id_child != 0) {
        return;
    }
    let raw = GLOBAL_HWND.load(Ordering::Relaxed);
    if raw != 0 {
        let _ = PostMessageW(
            Some(HWND(raw as *mut c_void)),
            WM_CAPTION_CHANGED,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => return LRESULT(3), // MA_NOACTIVATE
        WM_LBUTTONDOWN => {
            APP.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut() {
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    let mut wr = RECT::default();
                    let _ = GetWindowRect(hwnd, &mut wr);
                    st.dragging = true;
                    st.drag_moved = false;
                    st.drag_start_cursor = pt;
                    st.drag_start_win = POINT { x: wr.left, y: wr.top };
                    SetCapture(hwnd);
                }
            });
            return LRESULT(0);
        }
        WM_MOUSEMOVE => {
            APP.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut() {
                    if st.dragging {
                        let mut pt = POINT::default();
                        let _ = GetCursorPos(&mut pt);
                        let dx = pt.x - st.drag_start_cursor.x;
                        let dy = pt.y - st.drag_start_cursor.y;
                        if dx.abs() > 3 || dy.abs() > 3 {
                            st.drag_moved = true;
                        }
                        if st.drag_moved {
                            let _ = SetWindowPos(
                                hwnd,
                                Some(HWND_TOPMOST),
                                st.drag_start_win.x + dx,
                                st.drag_start_win.y + dy,
                                0,
                                0,
                                SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                            );
                        }
                    }
                }
            });
            return LRESULT(0);
        }
        WM_LBUTTONUP => {
            APP.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut() {
                    if st.dragging {
                        let _ = ReleaseCapture();
                        st.dragging = false;
                        if st.drag_moved {
                            save_window_position(hwnd, &mut st.settings, st.renderer.dpi_scale);
                        } else {
                            toggle_morph(st);
                        }
                    }
                }
            });
            return LRESULT(0);
        }
        WM_KEYDOWN => {
            if wparam.0 as u16 == VK_ESCAPE.0 {
                APP.with(|cell| {
                    if let Some(st) = cell.borrow_mut().as_mut() {
                        if st.expanded {
                            toggle_morph(st);
                        }
                    }
                });
            }
            return LRESULT(0);
        }
        WM_RBUTTONUP => {
            show_context_menu(hwnd);
            return LRESULT(0);
        }
        WM_TRAY_ICON => {
            if lparam.0 as u32 == WM_RBUTTONUP {
                show_context_menu(hwnd);
            }
            return LRESULT(0);
        }
        WM_COMMAND => {
            match wparam.0 & 0xFFFF {
                CMD_RESET_POS => {
                    APP.with(|cell| {
                        if let Some(st) = cell.borrow_mut().as_mut() {
                            st.settings.free_right = 28;
                            st.settings.free_bottom = 64;
                            let _ = st.settings.save(&runtime_root());
                            position_window_from_settings(
                                hwnd,
                                &st.settings,
                                st.renderer.px_w as i32,
                                st.renderer.px_h as i32,
                                st.renderer.dpi_scale,
                            );
                        }
                    });
                }
                CMD_SOURCE_AUTO | CMD_SOURCE_LOCAL | CMD_SOURCE_REMOTE => {
                    let src = match wparam.0 & 0xFFFF {
                        CMD_SOURCE_LOCAL => "local",
                        CMD_SOURCE_REMOTE => "remote",
                        _ => "auto",
                    };
                    let connect_path = runtime_root().join("t3-connect.json");
                    if set_connect_source(&connect_path, src).is_ok() {
                        APP.with(|cell| {
                            if let Some(st) = cell.borrow_mut().as_mut() {
                                st.engine.notify_config_changed();
                            }
                        });
                    }
                }
                CMD_EXIT_HUD => {
                    let _ = DestroyWindow(hwnd);
                }
                _ => {}
            }
            return LRESULT(0);
        }
        WM_CAPTION_CHANGED => {
            APP.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut() {
                    let cap = st.session_window.read_caption(GetForegroundWindow());
                    st.last_caption_poll = Instant::now();
                    st.engine.set_caption(cap);
                }
            });
            return LRESULT(0);
        }
        WM_TELEMETRY_READY | WM_TIMER => {
            APP.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut() {
                    if msg == WM_TIMER
                        && st.last_caption_poll.elapsed() >= Duration::from_millis(180)
                    {
                        st.last_caption_poll = Instant::now();
                        let cap = st.session_window.read_caption(GetForegroundWindow());
                        st.engine.set_caption(cap);
                    }
                    tick_frame(st, msg == WM_TELEMETRY_READY);
                }
            });
            return LRESULT(0);
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            return LRESULT(0);
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn toggle_morph(st: &mut AppState) {
    st.expanded = !st.expanded;
    st.morphing = true;
    st.morph_start_x = st.pose.px;
    st.morph_start_y = st.pose.py;
    st.morph_started_at = Instant::now();
    tick_frame(st, true);
}

fn tick_frame(st: &mut AppState, force: bool) {
    let now = Instant::now();
    let dt_ms = now.duration_since(st.last_frame_at).as_secs_f32() * 1000.0;
    st.last_frame_at = now;
    let dt_clamped = dt_ms.min(100.0);

    let snap = st.engine.latest();
    let usage = snap.used_pct_x10.unwrap_or(0) as f32 / 10.0;
    let pal = resolve_palette(snap.atmosphere, usage, snap.warn_usage_pct as f32);

    if st.morphing {
        let elapsed = now.duration_since(st.morph_started_at).as_secs_f64() * 1000.0;
        let dur = if st.expanded { 330.0 } else { 250.0 };
        st.pose = evaluate_morph(st.morph_start_x, st.morph_start_y, st.expanded, elapsed);
        if elapsed >= dur {
            st.morphing = false;
        }
    }

    let animating_edge = pal.motion.lap_ms > 0.0;
    if !force && !st.morphing && !animating_edge {
        return;
    }

    if animating_edge {
        let tps = snap.tok_per_sec_x10.unwrap_or(0) as f32 / 10.0;
        let rate = if matches!(
            snap.atmosphere,
            AtmosphereState::Streaming | AtmosphereState::Warning | AtmosphereState::Critical
        ) {
            1.0 - 1.2 * (-tps.max(0.0) / 55.0).exp_m1()
        } else {
            1.0
        };
        st.orbit_phase = (st.orbit_phase + dt_clamped * rate / pal.motion.lap_ms).fract();
        st.breath_phase = (st.breath_phase + dt_clamped / pal.motion.breath_ms).fract();
    }

    let clip_x = MARGIN_DIP + (PANEL_W_DIP - st.pose.width);
    let clip_y = MARGIN_DIP + (PANEL_H_DIP - st.pose.height);
    let clip_key = (
        (clip_x * 10.0) as i32,
        (clip_y * 10.0) as i32,
        (st.pose.width * 10.0) as i32,
        (st.pose.height * 10.0) as i32,
    );
    if clip_key != st.last_clip_key {
        st.last_clip_key = clip_key;
        st.backdrop.update_clip(
            st.hwnd,
            &st.renderer.d2d_factory,
            clip_x,
            clip_y,
            st.pose.width,
            st.pose.height,
            st.pose.radius,
            st.pose.smoothing,
            st.renderer.dpi_scale as f64,
        );
    }
    let _ = st.renderer.render_frame(
        &snap,
        st.pose,
        st.expanded,
        st.orbit_phase,
        st.breath_phase,
        true,
    );
    st.backdrop.commit();
}

fn position_window_from_settings(hwnd: HWND, s: &HudSettings, px_w: i32, px_h: i32, dpi_scale: f32) {
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let _ = GetMonitorInfoW(hmon, &mut mi);
        let work = mi.rcWork;
        let raw_x = work.right - px_w - ((s.free_right as f32) * dpi_scale).round() as i32;
        let raw_y = work.bottom - px_h - ((s.free_bottom as f32) * dpi_scale).round() as i32;
        let x = raw_x.clamp(work.left, (work.right - px_w).max(work.left));
        let y = raw_y.clamp(work.top, (work.bottom - px_h).max(work.top));
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, px_w, px_h, SWP_NOACTIVATE);
    }
}

fn save_window_position(hwnd: HWND, s: &mut HudSettings, dpi_scale: f32) {
    let mut wr = RECT::default();
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let _ = GetWindowRect(hwnd, &mut wr);
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let _ = GetMonitorInfoW(hmon, &mut mi);
    }
    let work = mi.rcWork;
    s.free_right = (((work.right - wr.right) as f32) / dpi_scale).round().max(0.0) as i32;
    s.free_bottom = (((work.bottom - wr.bottom) as f32) / dpi_scale).round().max(0.0) as i32;
    let _ = s.save(&runtime_root());
}

fn add_tray_icon(hwnd: HWND) {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY_ICON,
        hIcon: unsafe { LoadIconW(None, IDI_APPLICATION).unwrap_or_default() },
        ..Default::default()
    };
    let tip = to_wide("T3 Glass HUD (Native Rust)");
    for (dst, &src) in nid.szTip.iter_mut().zip(tip.iter()) {
        *dst = src;
    }
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

fn remove_tray_icon(hwnd: HWND) {
    let nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        ..Default::default()
    };
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

fn show_context_menu(hwnd: HWND) {
    unsafe {
        if let Ok(menu) = CreatePopupMenu() {
            let connect_path = runtime_root().join("t3-connect.json");
            if let Some(cur_src) = read_connect_source(&connect_path) {
                for (cmd, val, label) in [
                    (CMD_SOURCE_AUTO, "auto", "会话来源：自动 (Auto)"),
                    (CMD_SOURCE_LOCAL, "local", "会话来源：仅本机 (Local)"),
                    (CMD_SOURCE_REMOTE, "remote", "会话来源：仅远端 (Remote)"),
                ] {
                    let flags = if cur_src == val {
                        MF_STRING | MF_CHECKED
                    } else {
                        MF_STRING
                    };
                    let _ = AppendMenuW(menu, flags, cmd, PCWSTR(to_wide(label).as_ptr()));
                }
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            }
            let _ = AppendMenuW(menu, MF_STRING, CMD_RESET_POS, PCWSTR(to_wide("重置桌面位置").as_ptr()));
            let _ = AppendMenuW(menu, MF_STRING, CMD_EXIT_HUD, PCWSTR(to_wide("退出悬浮窗").as_ptr()));
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(hwnd);
            let _ = TrackPopupMenu(menu, TPM_RIGHTALIGN | TPM_BOTTOMALIGN, pt.x, pt.y, Some(0), hwnd, None);
            let _ = DestroyMenu(menu);
        }
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
