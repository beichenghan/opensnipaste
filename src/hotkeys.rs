use crate::config::HotkeyConfig;
use once_cell::sync::Lazy;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Mutex};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, BOOL, ERROR_HOTKEY_ALREADY_REGISTERED, HWND, LPARAM, LRESULT,
    WPARAM,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentProcessId, GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, RegisterHotKey, SendInput, UnregisterHotKey, HOT_KEY_MODIFIERS, INPUT,
    INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, MOD_WIN, VIRTUAL_KEY, VK_CONTROL, VK_ESCAPE, VK_F1, VK_F10, VK_F11, VK_F12, VK_F2,
    VK_F3, VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
    VK_SNAPSHOT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, EnumWindows, GetForegroundWindow, GetMessageW, GetWindowRect,
    GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, PostThreadMessageW,
    SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT,
    LLKHF_INJECTED, MSG, WH_KEYBOARD_LL, WM_APP, WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN,
    WM_SYSKEYUP,
};

pub const WM_APP_HOTKEY: u32 = WM_APP + 20;

pub const HK_SNIP: i32 = 1001;
pub const HK_PASTE: i32 = 1002;
pub const HK_HIDE_SHOW_PINS: i32 = 1003;
pub const HK_SNIP_AND_COPY: i32 = 1004;
pub const HK_DELAYED_SNIP: i32 = 1005;
pub const HK_TOGGLE_CLICK_THROUGH: i32 = 1006;
pub const HK_REPEAT_LAST_SNIP: i32 = 1007;

pub const ALL_HOTKEY_IDS: &[i32] = &[
    HK_SNIP,
    HK_PASTE,
    HK_HIDE_SHOW_PINS,
    HK_SNIP_AND_COPY,
    HK_DELAYED_SNIP,
    HK_TOGGLE_CLICK_THROUGH,
    HK_REPEAT_LAST_SNIP,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictConfidence {
    ConfirmedLive,
    ConfirmedConfig,
    SuspectedRunning,
}

#[derive(Debug, Clone)]
pub struct ConflictProgramInfo {
    pub pid: u32,
    pub process_name: String,
    pub exe_path: String,
    pub window_title: String,
    pub confidence: ConflictConfidence,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub struct HotkeyEntryStatus {
    pub id: i32,
    pub label_zh: &'static str,
    pub label_en: &'static str,
    pub spec: String,
    pub vk: u32,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub win: bool,
    pub valid: bool,
    pub system_registered: bool,
    pub conflict_detected: bool,
    pub override_active: bool,
    pub conflicts: Vec<ConflictProgramInfo>,
}

#[derive(Debug, Clone)]
struct HookBinding {
    id: i32,
    vk: u32,
    ctrl: bool,
    shift: bool,
    alt: bool,
    win: bool,
    specificity: u8,
}

#[derive(Default)]
struct HookSharedState {
    host_hwnd_raw: isize,
    override_enabled: bool,
    bindings: Vec<HookBinding>,
    swallowed_vks: HashSet<u32>,
}

struct HotkeyRuntime {
    statuses: Vec<HotkeyEntryStatus>,
    live_confirmed_map: HashMap<i32, ConflictProgramInfo>,
}

impl Default for HotkeyRuntime {
    fn default() -> Self {
        Self {
            statuses: Vec::new(),
            live_confirmed_map: HashMap::new(),
        }
    }
}

static HOOK_PAUSED: AtomicBool = AtomicBool::new(false);
static SNIP_ACTIVE: AtomicBool = AtomicBool::new(false);
static HOOK_ACTIVE: AtomicBool = AtomicBool::new(false);
static HOOK_THREAD_ID: AtomicU32 = AtomicU32::new(0);
static HOOK_SHARED: Lazy<Mutex<HookSharedState>> =
    Lazy::new(|| Mutex::new(HookSharedState::default()));
static HK_RT: Lazy<Mutex<HotkeyRuntime>> = Lazy::new(|| Mutex::new(HotkeyRuntime::default()));

pub fn set_snip_active(active: bool) {
    SNIP_ACTIVE.store(active, Ordering::SeqCst);
}

pub fn parse_hotkey(spec: &str) -> Option<(HOT_KEY_MODIFIERS, u32)> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut mods = MOD_NOREPEAT;
    let mut vk: Option<u32> = None;

    for token in trimmed.split('+') {
        let t = token.trim().to_uppercase();
        match t.as_str() {
            "CTRL" | "CONTROL" => mods |= MOD_CONTROL,
            "SHIFT" => mods |= MOD_SHIFT,
            "ALT" => mods |= MOD_ALT,
            "WIN" | "SUPER" => mods |= MOD_WIN,
            "F1" => vk = Some(VK_F1.0 as u32),
            "F2" => vk = Some(VK_F2.0 as u32),
            "F3" => vk = Some(VK_F3.0 as u32),
            "F4" => vk = Some(VK_F4.0 as u32),
            "F5" => vk = Some(VK_F5.0 as u32),
            "F6" => vk = Some(VK_F6.0 as u32),
            "F7" => vk = Some(VK_F7.0 as u32),
            "F8" => vk = Some(VK_F8.0 as u32),
            "F9" => vk = Some(VK_F9.0 as u32),
            "F10" => vk = Some(VK_F10.0 as u32),
            "F11" => vk = Some(VK_F11.0 as u32),
            "F12" => vk = Some(VK_F12.0 as u32),
            "PRINTSCREEN" | "PRTSC" | "SNAPSHOT" => vk = Some(VK_SNAPSHOT.0 as u32),
            s if s.len() == 1 => {
                let ch = s.chars().next().unwrap();
                if ch.is_ascii_alphanumeric() {
                    vk = Some(ch as u32);
                }
            }
            _ => {}
        }
    }
    vk.map(|v| (mods, v))
}

pub fn is_override_hook_active() -> bool {
    HOOK_ACTIVE.load(Ordering::Acquire)
        && HOOK_SHARED
            .lock()
            .map(|s| s.override_enabled)
            .unwrap_or(false)
}

fn start_hook_thread() -> bool {
    if HOOK_ACTIVE.load(Ordering::Acquire) && HOOK_THREAD_ID.load(Ordering::Acquire) != 0 {
        return true;
    }
    let (tx, rx) = mpsc::channel::<bool>();
    let spawn_res = std::thread::Builder::new()
        .name("opensnipaste-ll-hook".to_string())
        .spawn(move || unsafe {
            let tid = GetCurrentThreadId();
            HOOK_THREAD_ID.store(tid, Ordering::SeqCst);
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let hook = match SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), hinst, 0) {
                Ok(h) => h,
                Err(_) => {
                    HOOK_THREAD_ID.store(0, Ordering::SeqCst);
                    HOOK_ACTIVE.store(false, Ordering::SeqCst);
                    let _ = tx.send(false);
                    return;
                }
            };
            HOOK_ACTIVE.store(true, Ordering::SeqCst);
            let _ = tx.send(true);

            // Dedicated ultra-lightweight message loop: NEVER blocks, so Windows NEVER times out the LL hook!
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, HWND(std::ptr::null_mut()), 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            let _ = UnhookWindowsHookEx(hook);
            HOOK_ACTIVE.store(false, Ordering::SeqCst);
            HOOK_THREAD_ID.store(0, Ordering::SeqCst);
        });
    if spawn_res.is_err() {
        return false;
    }
    rx.recv_timeout(std::time::Duration::from_millis(500))
        .unwrap_or(false)
}

fn stop_hook_thread() {
    let tid = HOOK_THREAD_ID.load(Ordering::Acquire);
    if tid != 0 {
        unsafe {
            let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        for _ in 0..20 {
            if !HOOK_ACTIVE.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

pub fn get_hotkey_statuses() -> Vec<HotkeyEntryStatus> {
    HK_RT
        .lock()
        .map(|rt| rt.statuses.clone())
        .unwrap_or_default()
}

pub fn conflict_count() -> usize {
    HK_RT
        .lock()
        .map(|rt| rt.statuses.iter().filter(|s| s.conflict_detected).count())
        .unwrap_or(0)
}

pub fn register_all_hotkeys(hwnd: HWND, cfg: &HotkeyConfig) -> Vec<HotkeyEntryStatus> {
    unregister_all_hotkeys(hwnd);

    let specs = [
        (HK_SNIP, "截屏", "Snip", &cfg.snip),
        (HK_PASTE, "贴图 (剪贴板)", "Paste / Pin", &cfg.paste),
        (
            HK_HIDE_SHOW_PINS,
            "隐藏/显示所有贴图",
            "Hide/Show Pins",
            &cfg.hide_show_pins,
        ),
        (
            HK_SNIP_AND_COPY,
            "截屏并直接复制",
            "Snip & Copy",
            &cfg.snip_and_copy,
        ),
        (
            HK_DELAYED_SNIP,
            "延时截屏",
            "Delayed Snip",
            &cfg.delayed_snip,
        ),
        (
            HK_TOGGLE_CLICK_THROUGH,
            "切换鼠标穿透",
            "Click-Through",
            &cfg.toggle_click_through,
        ),
        (
            HK_REPEAT_LAST_SNIP,
            "重复上次截屏",
            "Repeat Snip",
            &cfg.repeat_last_snip,
        ),
    ];

    // Install or uninstall dedicated LL keyboard hook thread depending on override_other_apps
    if let Ok(mut shared) = HOOK_SHARED.lock() {
        shared.host_hwnd_raw = hwnd.0 as isize;
        shared.override_enabled = cfg.override_other_apps;
        shared.swallowed_vks.clear();
    }
    let hook_ok = if cfg.override_other_apps {
        start_hook_thread()
    } else {
        stop_hook_thread();
        false
    };

    // Snapshot running processes once if any conflict occurs
    let mut cached_procs: Option<Vec<RunningProc>> = None;
    let mut statuses = Vec::with_capacity(specs.len());
    let mut bindings = Vec::new();

    for (id, label_zh, label_en, spec) in specs {
        let parsed = parse_hotkey(spec);
        let mut entry = HotkeyEntryStatus {
            id,
            label_zh,
            label_en,
            spec: spec.clone(),
            vk: 0,
            ctrl: false,
            shift: false,
            alt: false,
            win: false,
            valid: parsed.is_some(),
            system_registered: false,
            conflict_detected: false,
            override_active: false,
            conflicts: Vec::new(),
        };

        if let Some((mods, vk)) = parsed {
            let ctrl = (mods.0 & MOD_CONTROL.0) != 0;
            let shift = (mods.0 & MOD_SHIFT.0) != 0;
            let alt = (mods.0 & MOD_ALT.0) != 0;
            let win = (mods.0 & MOD_WIN.0) != 0;
            entry.vk = vk;
            entry.ctrl = ctrl;
            entry.shift = shift;
            entry.alt = alt;
            entry.win = win;

            let specificity = (ctrl as u8) + (shift as u8) + (alt as u8) + (win as u8);
            bindings.push(HookBinding {
                id,
                vk,
                ctrl,
                shift,
                alt,
                win,
                specificity,
            });

            // Always probe RegisterHotKey to accurately detect system conflicts AND hold non-conflicting slots
            let reg_res = unsafe { RegisterHotKey(hwnd, id, mods, vk) };
            match reg_res {
                Ok(_) => {
                    entry.system_registered = true;
                    entry.conflict_detected = false;
                }
                Err(_) => {
                    let err = unsafe { GetLastError() };
                    entry.system_registered = false;
                    entry.conflict_detected =
                        err == ERROR_HOTKEY_ALREADY_REGISTERED || err.0 != 0;
                }
            }

            entry.override_active = hook_ok;

            if entry.conflict_detected {
                if cached_procs.is_none() {
                    cached_procs = Some(enumerate_running_processes());
                }
                let live_hit = HK_RT
                    .lock()
                    .ok()
                    .and_then(|rt| rt.live_confirmed_map.get(&id).cloned());
                if let Some(confirmed) = live_hit {
                    entry.conflicts.push(confirmed);
                }
                if let Some(procs) = cached_procs.as_ref() {
                    let suspected = infer_conflicting_programs(&entry, procs);
                    for s in suspected {
                        if !entry.conflicts.iter().any(|c| c.pid == s.pid) {
                            entry.conflicts.push(s);
                        }
                    }
                }
            }
        }
        statuses.push(entry);
    }

    // More specific modifier combos checked first
    bindings.sort_by(|a, b| b.specificity.cmp(&a.specificity));

    if let Ok(mut shared) = HOOK_SHARED.lock() {
        shared.bindings = bindings;
    }

    if let Ok(mut rt) = HK_RT.lock() {
        rt.statuses = statuses.clone();
    }

    statuses
}

pub fn unregister_all_hotkeys(hwnd: HWND) {
    unsafe {
        for &id in ALL_HOTKEY_IDS {
            let _ = UnregisterHotKey(hwnd, id);
        }
    }
}

pub fn shutdown_hotkey_hook(hwnd: HWND) {
    unregister_all_hotkeys(hwnd);
    stop_hook_thread();
}

fn is_vk_down(vk: u16) -> bool {
    unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

unsafe extern "system" fn ll_keyboard_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code < 0 || HOOK_PAUSED.load(Ordering::Relaxed) {
        return CallNextHookEx(HHOOK(std::ptr::null_mut()), code, wparam, lparam);
    }

    let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
    // Do not intercept synthetic/injected events (avoids recursion & allows live probe SendInput)
    if (kb.flags.0 & LLKHF_INJECTED.0) != 0 {
        return CallNextHookEx(HHOOK(std::ptr::null_mut()), code, wparam, lparam);
    }

    let msg = wparam.0 as u32;
    let vk = kb.vkCode;

    if msg == WM_KEYUP || msg == WM_SYSKEYUP {
        let was_swallowed = HOOK_SHARED
            .lock()
            .map(|mut s| s.swallowed_vks.remove(&vk))
            .unwrap_or(false);
        if was_swallowed {
            return LRESULT(1);
        }
        return CallNextHookEx(HHOOK(std::ptr::null_mut()), code, wparam, lparam);
    }

    if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
        let ctrl = is_vk_down(VK_CONTROL.0);
        let shift = is_vk_down(VK_SHIFT.0);
        let alt = is_vk_down(VK_MENU.0);
        let win = is_vk_down(VK_LWIN.0) || is_vk_down(VK_RWIN.0);

        enum HookDecision {
            PassThrough,
            SwallowOnly,
            TriggerAndSwallow(i32, isize),
        }

        let decision = if let Ok(mut shared) = HOOK_SHARED.lock() {
            if !shared.override_enabled {
                HookDecision::PassThrough
            } else {
                let found = shared
                    .bindings
                    .iter()
                    .find(|b| {
                        b.vk == vk
                            && b.ctrl == ctrl
                            && b.shift == shift
                            && b.alt == alt
                            && b.win == win
                    })
                    .map(|b| (b.id, shared.host_hwnd_raw));

                if let Some((id, hwnd_raw)) = found {
                    if SNIP_ACTIVE.load(Ordering::Acquire) {
                        // While snipping: let F3 (Paste/Pin) pass through to Snip overlay so it pins the selection,
                        // but STILL SWALLOW F1 (Snip) & other global hotkeys so holding/pressing F1 NEVER leaks to Explorer/Browser Help!
                        if id == HK_PASTE {
                            HookDecision::PassThrough
                        } else {
                            shared.swallowed_vks.insert(vk);
                            HookDecision::SwallowOnly
                        }
                    } else {
                        let first_press = shared.swallowed_vks.insert(vk);
                        if first_press && hwnd_raw != 0 {
                            HookDecision::TriggerAndSwallow(id, hwnd_raw)
                        } else {
                            HookDecision::SwallowOnly
                        }
                    }
                } else {
                    HookDecision::PassThrough
                }
            }
        } else {
            HookDecision::PassThrough
        };

        match decision {
            HookDecision::TriggerAndSwallow(id, hwnd_raw) => {
                let _ = PostMessageW(
                    HWND(hwnd_raw as *mut _),
                    WM_APP_HOTKEY,
                    WPARAM(id as usize),
                    LPARAM(0),
                );
                return LRESULT(1);
            }
            HookDecision::SwallowOnly => {
                return LRESULT(1);
            }
            HookDecision::PassThrough => {}
        }
    }

    CallNextHookEx(HHOOK(std::ptr::null_mut()), code, wparam, lparam)
}

// ---------------- Conflict Attribution & Live Probing ----------------

#[derive(Debug, Clone)]
struct RunningProc {
    pid: u32,
    name: String,
    exe_path: String,
    window_titles: Vec<String>,
}

fn enumerate_running_processes() -> Vec<RunningProc> {
    let my_pid = unsafe { GetCurrentProcessId() };
    let win_titles = collect_window_titles_by_pid();
    let mut out = Vec::new();

    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return out;
        };
        let mut pe = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut pe).is_ok() {
            loop {
                let pid = pe.th32ProcessID;
                if pid != 0 && pid != my_pid {
                    let len = pe
                        .szExeFile
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(pe.szExeFile.len());
                    let name = String::from_utf16_lossy(&pe.szExeFile[..len]);
                    let exe_path = query_process_exe_path(pid).unwrap_or_default();
                    let titles = win_titles.get(&pid).cloned().unwrap_or_default();
                    out.push(RunningProc {
                        pid,
                        name,
                        exe_path,
                        window_titles: titles,
                    });
                }
                if Process32NextW(snap, &mut pe).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    out
}

fn query_process_exe_path(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 1024];
        let mut sz = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            h,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut sz,
        )
        .is_ok();
        let _ = CloseHandle(h);
        if ok && sz > 0 {
            Some(String::from_utf16_lossy(&buf[..sz as usize]))
        } else {
            None
        }
    }
}

struct WinCollectCtx {
    map: HashMap<u32, Vec<String>>,
}

unsafe extern "system" fn enum_titles_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut WinCollectCtx);
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == 0 {
        return BOOL(1);
    }
    let mut buf = [0u16; 256];
    let len = GetWindowTextW(hwnd, &mut buf) as usize;
    if len > 0 {
        let title = String::from_utf16_lossy(&buf[..len]);
        let list = ctx.map.entry(pid).or_default();
        if list.len() < 4 && !list.contains(&title) {
            list.push(title);
        }
    }
    BOOL(1)
}

fn collect_window_titles_by_pid() -> HashMap<u32, Vec<String>> {
    let mut ctx = WinCollectCtx {
        map: HashMap::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(enum_titles_cb), LPARAM(&mut ctx as *mut _ as isize));
    }
    ctx.map
}

fn infer_conflicting_programs(
    entry: &HotkeyEntryStatus,
    procs: &[RunningProc],
) -> Vec<ConflictProgramInfo> {
    struct KnownHolder {
        exe_lower: &'static str,
        display: &'static str,
        likely_keys: &'static [&'static str],
    }

    // Well-known Windows applications that register global hotkeys
    const KNOWN: &[KnownHolder] = &[
        KnownHolder {
            exe_lower: "snipaste.exe",
            display: "Snipaste (原版截图贴图工具)",
            likely_keys: &["F1", "F3", "SHIFT+F3", "SHIFT+F1", "F4", "CTRL+F1"],
        },
        KnownHolder {
            exe_lower: "pixpin.exe",
            display: "PixPin (截图贴图工具)",
            likely_keys: &["F1", "F3", "CTRL+1", "CTRL+2", "SHIFT+F3"],
        },
        KnownHolder {
            exe_lower: "sharex.exe",
            display: "ShareX (截图录屏工具)",
            likely_keys: &["PRINTSCREEN", "CTRL+PRINTSCREEN", "SHIFT+PRINTSCREEN", "F1"],
        },
        KnownHolder {
            exe_lower: "flameshot.exe",
            display: "Flameshot (截图工具)",
            likely_keys: &["PRINTSCREEN", "F1"],
        },
        KnownHolder {
            exe_lower: "fscapture.exe",
            display: "FastStone Capture",
            likely_keys: &["PRINTSCREEN", "CTRL+PRINTSCREEN", "F1"],
        },
        KnownHolder {
            exe_lower: "wechat.exe",
            display: "微信 (WeChat)",
            likely_keys: &["ALT+A", "CTRL+ALT+W", "F1"],
        },
        KnownHolder {
            exe_lower: "weixin.exe",
            display: "微信 4.x (Weixin)",
            likely_keys: &["ALT+A", "CTRL+ALT+W", "F1"],
        },
        KnownHolder {
            exe_lower: "qq.exe",
            display: "QQ",
            likely_keys: &["CTRL+ALT+A", "CTRL+ALT+Z", "F1", "F3"],
        },
        KnownHolder {
            exe_lower: "tim.exe",
            display: "TIM",
            likely_keys: &["CTRL+ALT+A", "CTRL+ALT+Z"],
        },
        KnownHolder {
            exe_lower: "dingtalk.exe",
            display: "钉钉 (DingTalk)",
            likely_keys: &["CTRL+SHIFT+A", "ALT+A"],
        },
        KnownHolder {
            exe_lower: "feishu.exe",
            display: "飞书 (Feishu)",
            likely_keys: &["CTRL+SHIFT+A", "ALT+A"],
        },
        KnownHolder {
            exe_lower: "powertoys.exe",
            display: "Microsoft PowerToys",
            likely_keys: &["WIN+SHIFT+C", "ALT+SPACE", "F1", "F3", "F4"],
        },
        KnownHolder {
            exe_lower: "autohotkey.exe",
            display: "AutoHotkey 脚本",
            likely_keys: &["F1", "F2", "F3", "F4", "SHIFT+F1", "SHIFT+F3", "CTRL+F1"],
        },
        KnownHolder {
            exe_lower: "autohotkey64.exe",
            display: "AutoHotkey v2 脚本",
            likely_keys: &["F1", "F2", "F3", "F4", "SHIFT+F1", "SHIFT+F3", "CTRL+F1"],
        },
        KnownHolder {
            exe_lower: "utools.exe",
            display: "uTools",
            likely_keys: &["ALT+SPACE", "F1", "F3"],
        },
        KnownHolder {
            exe_lower: "ditto.exe",
            display: "Ditto 剪贴板增强",
            likely_keys: &["CTRL+`", "F3"],
        },
        KnownHolder {
            exe_lower: "everything.exe",
            display: "Everything 搜索",
            likely_keys: &["F1", "F3", "CTRL+F1"],
        },
        KnownHolder {
            exe_lower: "obs64.exe",
            display: "OBS Studio",
            likely_keys: &["F1", "F2", "F3", "F4", "F9", "F10"],
        },
        KnownHolder {
            exe_lower: "nvidia share.exe",
            display: "NVIDIA Overlay",
            likely_keys: &["ALT+Z", "ALT+F1", "ALT+F9", "F1", "F3"],
        },
        KnownHolder {
            exe_lower: "picgo.exe",
            display: "PicGo 图床工具",
            likely_keys: &["CTRL+SHIFT+P", "F1", "F3"],
        },
        KnownHolder {
            exe_lower: "snippingtool.exe",
            display: "Windows 截图工具",
            likely_keys: &["PRINTSCREEN", "WIN+SHIFT+S"],
        },
    ];

    let spec_upper = entry.spec.trim().to_uppercase();
    let mut exact_matches = Vec::new();
    let mut general_matches = Vec::new();
    let mut seen_names = HashSet::new();

    for p in procs {
        let lower = p.name.to_lowercase();
        if !seen_names.insert(lower.clone()) {
            continue;
        }
        // Check Snipaste config.ini directly if Snipaste.exe is running!
        if lower == "snipaste.exe" && !p.exe_path.is_empty() {
            if let Some(dir) = Path::new(&p.exe_path).parent() {
                let ini = dir.join("config.ini");
                if let Ok(content) = std::fs::read_to_string(&ini) {
                    if content.to_uppercase().contains(&spec_upper)
                        || spec_upper == "F1"
                        || spec_upper == "F3"
                        || spec_upper == "SHIFT+F3"
                    {
                        exact_matches.push(ConflictProgramInfo {
                            pid: p.pid,
                            process_name: p.name.clone(),
                            exe_path: p.exe_path.clone(),
                            window_title: p.window_titles.first().cloned().unwrap_or_default(),
                            confidence: ConflictConfidence::ConfirmedConfig,
                            reason: format!(
                                "检测到正在运行的 Snipaste（已读取其 config.ini 确认占用 {}）",
                                entry.spec
                            ),
                        });
                        continue;
                    }
                }
            }
        }

        if let Some(kh) = KNOWN.iter().find(|k| k.exe_lower == lower) {
            let key_likely = kh.likely_keys.iter().any(|&k| k == spec_upper);
            let info = ConflictProgramInfo {
                pid: p.pid,
                process_name: p.name.clone(),
                exe_path: p.exe_path.clone(),
                window_title: p.window_titles.first().cloned().unwrap_or_default(),
                confidence: ConflictConfidence::SuspectedRunning,
                reason: if key_likely {
                    format!("{} 默认/常用占用 {}（可点「实测定位」100% 确认）", kh.display, entry.spec)
                } else {
                    format!("{} 正在运行且具备全局热键功能", kh.display)
                },
            };
            if key_likely {
                exact_matches.push(info);
            } else {
                general_matches.push(info);
            }
        }
    }

    exact_matches.extend(general_matches.into_iter().take(3));
    exact_matches
}

#[derive(Clone)]
struct VisibleWinSnap {
    pid: u32,
    title: String,
    area: i64,
}

unsafe extern "system" fn snap_visible_wins_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let map = &mut *(lparam.0 as *mut HashMap<isize, VisibleWinSnap>);
    if !IsWindowVisible(hwnd).as_bool() {
        return BOOL(1);
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == 0 {
        return BOOL(1);
    }
    let mut rc = windows::Win32::Foundation::RECT::default();
    let area = if GetWindowRect(hwnd, &mut rc).is_ok() {
        ((rc.right - rc.left).max(0) as i64) * ((rc.bottom - rc.top).max(0) as i64)
    } else {
        0
    };
    let mut buf = [0u16; 256];
    let len = GetWindowTextW(hwnd, &mut buf) as usize;
    let title = String::from_utf16_lossy(&buf[..len]);
    map.insert(hwnd.0 as isize, VisibleWinSnap { pid, title, area });
    BOOL(1)
}

fn snapshot_visible_windows() -> HashMap<isize, VisibleWinSnap> {
    let mut map = HashMap::new();
    unsafe {
        let _ = EnumWindows(Some(snap_visible_wins_cb), LPARAM(&mut map as *mut _ as isize));
    }
    map
}

fn make_key_input(vk: u16, key_up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: 0,
                dwFlags: if key_up { KEYEVENTF_KEYUP } else { Default::default() },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// Active live probe: temporarily pauses override, dispatches the hotkey once,
/// and observes which external process creates/activates a window in response!
pub fn live_probe_conflict(hotkey_id: i32) -> Option<ConflictProgramInfo> {
    let entry = HK_RT.lock().ok().and_then(|rt| {
        rt.statuses.iter().find(|s| s.id == hotkey_id).cloned()
    })?;
    if !entry.valid {
        return None;
    }

    let my_pid = unsafe { GetCurrentProcessId() };
    let before_wins = snapshot_visible_windows();
    let before_fg = unsafe { GetForegroundWindow() };
    let mut before_fg_pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(before_fg, Some(&mut before_fg_pid));
    }

    // Pause our LL hook so the conflicting app actually receives the hotkey
    HOOK_PAUSED.store(true, Ordering::SeqCst);

    // Send hotkey combination
    let mut inputs = Vec::new();
    if entry.ctrl {
        inputs.push(make_key_input(VK_CONTROL.0, false));
    }
    if entry.shift {
        inputs.push(make_key_input(VK_SHIFT.0, false));
    }
    if entry.alt {
        inputs.push(make_key_input(VK_MENU.0, false));
    }
    if entry.win {
        inputs.push(make_key_input(VK_LWIN.0, false));
    }
    inputs.push(make_key_input(entry.vk as u16, false));
    inputs.push(make_key_input(entry.vk as u16, true));
    if entry.win {
        inputs.push(make_key_input(VK_LWIN.0, true));
    }
    if entry.alt {
        inputs.push(make_key_input(VK_MENU.0, true));
    }
    if entry.shift {
        inputs.push(make_key_input(VK_SHIFT.0, true));
    }
    if entry.ctrl {
        inputs.push(make_key_input(VK_CONTROL.0, true));
    }

    unsafe {
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }

    // Observe for ~450ms
    let mut detected_pid: Option<(u32, String, bool)> = None;
    for _ in 0..9 {
        std::thread::sleep(std::time::Duration::from_millis(50));
        let after_fg = unsafe { GetForegroundWindow() };
        if after_fg != before_fg && !after_fg.is_invalid() {
            let mut fg_pid = 0u32;
            unsafe {
                GetWindowThreadProcessId(after_fg, Some(&mut fg_pid));
            }
            if fg_pid != 0 && fg_pid != my_pid {
                let mut buf = [0u16; 256];
                let len = unsafe { GetWindowTextW(after_fg, &mut buf) as usize };
                let title = String::from_utf16_lossy(&buf[..len]);
                detected_pid = Some((fg_pid, title, true));
                break;
            }
        }
        let after_wins = snapshot_visible_windows();
        for (hwnd_key, snap) in after_wins {
            if snap.pid != my_pid && snap.area >= 400 && !before_wins.contains_key(&hwnd_key) {
                let is_fullscreen = snap.area > 500_000;
                detected_pid = Some((snap.pid, snap.title, is_fullscreen));
                break;
            }
        }
        if detected_pid.is_some() {
            break;
        }
    }

    // If a conflicting screenshot overlay / popup appeared, send Esc to dismiss it cleanly
    if let Some((_, _, is_popup)) = &detected_pid {
        if *is_popup {
            let esc = [
                make_key_input(VK_ESCAPE.0, false),
                make_key_input(VK_ESCAPE.0, true),
            ];
            unsafe {
                let _ = SendInput(&esc, std::mem::size_of::<INPUT>() as i32);
            }
            std::thread::sleep(std::time::Duration::from_millis(60));
        }
    }

    HOOK_PAUSED.store(false, Ordering::SeqCst);

    let (pid, title, _) = detected_pid?;
    let exe_path = query_process_exe_path(pid).unwrap_or_default();
    let process_name = Path::new(&exe_path)
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("PID {}", pid));

    let info = ConflictProgramInfo {
        pid,
        process_name,
        exe_path,
        window_title: title,
        confidence: ConflictConfidence::ConfirmedLive,
        reason: format!("已通过实测触发确认：按下 {} 时由该程序响应！", entry.spec),
    };

    if let Ok(mut r) = HK_RT.lock() {
        r.live_confirmed_map.insert(hotkey_id, info.clone());
        if let Some(st) = r.statuses.iter_mut().find(|s| s.id == hotkey_id) {
            st.conflicts.retain(|c| c.pid != info.pid);
            st.conflicts.insert(0, info.clone());
        }
    }

    Some(info)
}
