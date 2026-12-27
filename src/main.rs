#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod annotation;
mod capture;
mod clipboard;
mod config;
mod history;
mod hotkeys;
mod ocr;
mod pin;
mod render;
mod snip;
mod tray;
mod ui_egui;

use crate::clipboard::copy_image_to_clipboard;
use crate::config::{set_start_with_windows, to_wide, AppConfig};
use crate::history::{
    clear_all_history, delete_history_item, enforce_history_cap, history_dir, load_history_image,
    record_screenshot,
};
use crate::hotkeys::{
    conflict_count, get_hotkey_statuses, is_override_hook_active, register_all_hotkeys,
    shutdown_hotkey_hook, HK_DELAYED_SNIP, HK_HIDE_SHOW_PINS, HK_PASTE, HK_REPEAT_LAST_SNIP,
    HK_SNIP, HK_SNIP_AND_COPY, HK_TOGGLE_CLICK_THROUGH, WM_APP_HOTKEY,
};
use crate::pin::{
    are_pins_hidden, create_pin_from_clipboard, create_pin_from_image, destroy_all_pins,
    is_click_through_active, pin_count, set_pin_ocr_handler, switch_active_group, sync_pin_config,
    toggle_global_click_through, toggle_hide_show_all_pins,
};
use crate::render::{create_app_icon, render_text_card};
use crate::snip::{last_snip_region, open_save_image_dialog, start_snip, SnipOutcome};
use crate::tray::{
    show_tray_menu, TrayIcon, CMD_CONFLICT_PANEL, CMD_DELAYED_SNIP_3S, CMD_DELAYED_SNIP_5S,
    CMD_DESTROY_ALL_PINS, CMD_GROUP_BASE, CMD_HIDE_SHOW_PINS, CMD_HISTORY, CMD_OPEN_CONFIG_DIR,
    CMD_OPEN_SAVE_DIR, CMD_PASTE, CMD_PREFERENCES, CMD_QUIT, CMD_REPEAT_SNIP, CMD_SNIP,
    CMD_TOGGLE_CLICK_THROUGH, WM_TRAY_ICON,
};
use crate::ui_egui::{
    notify_history_changed, open_ocr_popup_for_image, pop_ui_commands, push_host_update,
    show_egui_window, shutdown_egui_window, PinStats, UiTab, UiToHostCmd, WM_APP_UI_CMD,
};
use std::cell::RefCell;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, KillTimer, LoadIconW,
    MessageBoxW, PostQuitMessage, RegisterClassW, SetTimer, TranslateMessage, MB_ICONINFORMATION,
    MB_OK, MSG, SW_SHOWNORMAL, WM_DESTROY, WM_HOTKEY, WM_LBUTTONUP, WM_RBUTTONUP, WM_TIMER,
    WNDCLASSW,
};

const TIMER_DELAYED_SNIP: usize = 5001;
const MAX_CRASH_LOG_BYTES: usize = 512 * 1024; // 512 KB strict upper bound for crash/error log

struct AppState {
    hwnd: HWND,
    config: AppConfig,
    tray: Option<TrayIcon>,
}

thread_local! {
    static APP: RefCell<Option<AppState>> = const { RefCell::new(None) };
}

fn crash_log_path() -> std::path::PathBuf {
    AppConfig::config_path()
        .parent()
        .map(|d| d.join("opensnipaste_crash.log"))
        .unwrap_or_else(|| std::path::PathBuf::from("opensnipaste_crash.log"))
}

pub(crate) fn append_log_capped(path: &std::path::Path, entry: &str, max_bytes: usize) {
    if max_bytes == 0 {
        return;
    }
    let entry_bytes = entry.as_bytes();
    let cur_len = std::fs::metadata(path).map(|m| m.len() as usize).unwrap_or(0);

    if cur_len + entry_bytes.len() <= max_bytes {
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut f| std::io::Write::write_all(&mut f, entry_bytes));
        return;
    }

    // Exceeds cap: keep the newest tail of existing log + new entry strictly within max_bytes
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    let mut combined = String::with_capacity(existing.len().min(max_bytes) + entry.len());
    combined.push_str(&existing);
    combined.push_str(entry);

    let keep_budget = (max_bytes / 2).max(entry_bytes.len().min(max_bytes));
    let mut start = combined.len().saturating_sub(keep_budget.min(max_bytes));
    while start < combined.len() && !combined.is_char_boundary(start) {
        start += 1;
    }
    // Snap forward to next newline if there's room so lines stay clean
    if let Some(nl) = combined[start..].find('\n') {
        let after_nl = start + nl + 1;
        if combined.len() - after_nl >= entry_bytes.len().min(max_bytes / 2) {
            start = after_nl;
        }
    }
    let trimmed = &combined[start..];
    // Final strict guarantee <= max_bytes
    let final_slice = if trimmed.len() > max_bytes {
        let mut s = trimmed.len() - max_bytes;
        while s < trimmed.len() && !trimmed.is_char_boundary(s) {
            s += 1;
        }
        &trimmed[s..]
    } else {
        trimmed
    };
    let _ = std::fs::write(path, final_slice.as_bytes());
}

fn install_crash_logger() {
    std::panic::set_hook(Box::new(|info| {
        let log_path = crash_log_path();
        let bt = std::backtrace::Backtrace::force_capture();
        let msg = format!(
            "[{}] PANIC: {}\nBacktrace:\n{}\n\n",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
            info,
            bt
        );
        append_log_capped(&log_path, &msg, MAX_CRASH_LOG_BYTES);
    }));
}

fn main() {
    install_crash_logger();
    unsafe {
        // 1. Per-Monitor DPI Awareness V2
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);

        // 2. Single-instance lock
        let mutex_name = to_wide("Global\\OpenSnipaste_SingleInstance_Mutex");
        let _mutex = CreateMutexW(None, true, PCWSTR(mutex_name.as_ptr()));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let msg = to_wide("OpenSnipaste 已在后台运行（请查看系统托盘图标）。\n按 F1 截屏，按 F3 贴图。");
            let cap = to_wide("OpenSnipaste");
            MessageBoxW(HWND(std::ptr::null_mut()), PCWSTR(msg.as_ptr()), PCWSTR(cap.as_ptr()), MB_OK | MB_ICONINFORMATION);
            return;
        }

        // 3. Initialize COM for UI Automation & native dialogs
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    let config = AppConfig::load();
    sync_pin_config(&config);

    let cls = to_wide("OpenSnipasteHostWindow");
    let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };
    let wc = WNDCLASSW {
        lpfnWndProc: Some(host_wnd_proc),
        hInstance: hinst.into(),
        lpszClassName: PCWSTR(cls.as_ptr()),
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&wc);
    }

    let title = to_wide("OpenSnipaste");
    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls.as_ptr()),
            PCWSTR(title.as_ptr()),
            Default::default(),
            0,
            0,
            0,
            0,
            None,
            None,
            hinst,
            None,
        )
        .expect("Failed to create host window")
    };

    let hicon = unsafe { LoadIconW(hinst, PCWSTR(1 as *const u16)) }
        .ok()
        .filter(|h| !h.is_invalid())
        .unwrap_or_else(create_app_icon);
    let tip = format!(
        "OpenSnipaste ({} 截屏 | {} 贴图)",
        config.hotkeys.snip, config.hotkeys.paste
    );
    let tray = TrayIcon::new(hwnd, hicon, &tip);
    let statuses = register_all_hotkeys(hwnd, &config.hotkeys);
    let conflicted: Vec<String> = statuses
        .iter()
        .filter(|s| s.conflict_detected)
        .map(|s| format!("{}({})", s.label_zh, s.spec))
        .collect();

    if conflicted.is_empty() {
        tray.show_balloon(
            "OpenSnipaste 已启动",
            &format!(
                "按 {} 截屏，{} 贴图，{} 隐藏/显示贴图",
                config.hotkeys.snip, config.hotkeys.paste, config.hotkeys.hide_show_pins
            ),
        );
    } else if config.hotkeys.override_other_apps && is_override_hook_active() {
        tray.show_balloon(
            "OpenSnipaste 检测到热键冲突（已强制覆盖）",
            &format!(
                "冲突热键 {} 已被底层钩子接管覆盖；右键托盘 → 快捷键冲突查看 可定位占用程序。",
                conflicted.join("、")
            ),
        );
    } else {
        tray.show_balloon(
            "OpenSnipaste 热键冲突提示",
            &format!(
                "热键已被占用: {}。右键托盘 → 快捷键冲突查看 可定位程序并开启强制覆盖。",
                conflicted.join("、")
            ),
        );
    }

    APP.with(|a| {
        *a.borrow_mut() = Some(AppState {
            hwnd,
            config,
            tray: Some(tray),
        });
    });

    set_pin_ocr_handler(Box::new(|img| {
        launch_ocr_for_image(img);
    }));

    // Standard Win32 event loop
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, HWND(std::ptr::null_mut()), 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // Cleanup
    shutdown_egui_window();
    destroy_all_pins();
    shutdown_hotkey_hook(hwnd);
    APP.with(|a| {
        *a.borrow_mut() = None;
    });
    unsafe {
        CoUninitialize();
    }
}

fn launch_snip(instant_copy: bool, repeat_last: bool) {
    let cfg = APP.with(|a| a.borrow().as_ref().map(|s| s.config.clone()));
    let Some(cfg) = cfg else {
        return;
    };
    let preset = if repeat_last {
        last_snip_region()
    } else {
        None
    };

    let cfg_for_cb = cfg.clone();
    if let Err(e) = start_snip(
        cfg,
        instant_copy,
        preset,
        Box::new(move |outcome| match outcome {
            SnipOutcome::Cancelled => {}
            SnipOutcome::Copied { image, saved_path } => {
                record_screenshot(&image, "复制", cfg_for_cb.general.max_snip_history);
                notify_history_changed();
                if let Some(p) = saved_path {
                    notify_tray(
                        "OpenSnipaste",
                        &format!("已复制并自动保存到: {}", p.display()),
                    );
                }
            }
            SnipOutcome::Pinned {
                image,
                screen_x,
                screen_y,
            } => {
                record_screenshot(&image, "贴图", cfg_for_cb.general.max_snip_history);
                notify_history_changed();
                create_pin_from_image(image, screen_x, screen_y, &cfg_for_cb);
            }
            SnipOutcome::Saved { path, image } => {
                record_screenshot(&image, "保存", cfg_for_cb.general.max_snip_history);
                notify_history_changed();
                notify_tray(
                    "OpenSnipaste 保存成功",
                    &format!("已保存至: {}", path.display()),
                );
            }
            SnipOutcome::Ocr { image } => {
                record_screenshot(&image, "OCR", cfg_for_cb.general.max_snip_history);
                notify_history_changed();
                launch_ocr_for_image(image);
            }
            SnipOutcome::ColorCopied { text } => {
                notify_tray(
                    "OpenSnipaste 取色成功",
                    &format!("已复制色值: {}", text),
                );
            }
        }),
    ) {
        log_runtime_error(&format!("start_snip failed: {}", e));
        notify_tray("OpenSnipaste 截屏错误", &e);
    }
}

fn log_runtime_error(text: &str) {
    let log_path = crash_log_path();
    let msg = format!(
        "[{}] ERROR: {}\n",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
        text
    );
    append_log_capped(&log_path, &msg, MAX_CRASH_LOG_BYTES);
}

fn launch_ocr_for_image(image: crate::render::RgbaImage) {
    let info = APP.with(|a| a.borrow().as_ref().map(|s| (s.hwnd, s.config.clone())));
    if let Some((hwnd, cfg)) = info {
        open_ocr_popup_for_image(hwnd, image, cfg, get_hotkey_statuses(), current_pin_stats());
    }
}

fn launch_delayed_snip(seconds: u32) {
    APP.with(|a| {
        if let Some(state) = a.borrow().as_ref() {
            unsafe {
                let _ = SetTimer(state.hwnd, TIMER_DELAYED_SNIP, seconds.max(1) * 1000, None);
            }
            if let Some(tray) = &state.tray {
                tray.show_balloon(
                    "OpenSnipaste 延时截屏",
                    &format!("{} 秒后开始截屏...", seconds.max(1)),
                );
            }
        }
    });
}

fn launch_paste() {
    let cfg = APP.with(|a| a.borrow().as_ref().map(|s| s.config.clone()));
    if let Some(cfg) = cfg {
        if create_pin_from_clipboard(&cfg).is_none() {
            notify_tray("OpenSnipaste", "剪贴板为空，暂无可贴内容");
        }
    }
}

fn notify_tray(title: &str, body: &str) {
    APP.with(|a| {
        if let Some(state) = a.borrow().as_ref() {
            if let Some(tray) = &state.tray {
                tray.show_balloon(title, body);
            }
        }
    });
}

fn open_folder_in_explorer(path: &str) {
    let _ = std::fs::create_dir_all(path);
    let op = to_wide("open");
    let target = to_wide(path);
    unsafe {
        ShellExecuteW(
            HWND(std::ptr::null_mut()),
            PCWSTR(op.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

fn dispatch_hotkey_id(id: i32) {
    match id {
        HK_SNIP => launch_snip(false, false),
        HK_SNIP_AND_COPY => launch_snip(true, false),
        HK_PASTE => launch_paste(),
        HK_HIDE_SHOW_PINS => toggle_hide_show_all_pins(),
        HK_DELAYED_SNIP => {
            let secs = APP.with(|a| {
                a.borrow()
                    .as_ref()
                    .map(|s| s.config.snip.delayed_snip_seconds)
                    .unwrap_or(3)
            });
            launch_delayed_snip(secs);
        }
        HK_TOGGLE_CLICK_THROUGH => {
            let active = toggle_global_click_through();
            notify_tray(
                "OpenSnipaste 鼠标穿透",
                if active {
                    "已开启所有贴图鼠标穿透（再按 F4 关闭）"
                } else {
                    "已关闭贴图鼠标穿透"
                },
            );
        }
        HK_REPEAT_LAST_SNIP => launch_snip(false, true),
        _ => {}
    }
}

fn current_pin_stats() -> PinStats {
    PinStats {
        count: pin_count(),
        hidden: are_pins_hidden(),
        click_through: is_click_through_active(),
    }
}

fn sync_egui_panel() {
    let cfg = APP.with(|a| a.borrow().as_ref().map(|s| s.config.clone()));
    if let Some(cfg) = cfg {
        push_host_update(&cfg, get_hotkey_statuses(), current_pin_stats());
    }
}

fn show_preferences_ui() {
    let info = APP.with(|a| a.borrow().as_ref().map(|s| (s.hwnd, s.config.clone())));
    if let Some((hwnd, cfg)) = info {
        let statuses = register_all_hotkeys(hwnd, &cfg.hotkeys);
        show_egui_window(hwnd, UiTab::General, cfg, statuses, current_pin_stats());
    }
}

fn show_history_ui() {
    let info = APP.with(|a| a.borrow().as_ref().map(|s| (s.hwnd, s.config.clone())));
    if let Some((hwnd, cfg)) = info {
        let statuses = get_hotkey_statuses();
        show_egui_window(hwnd, UiTab::History, cfg, statuses, current_pin_stats());
    }
}

fn show_conflicts_ui() {
    let info = APP.with(|a| a.borrow().as_ref().map(|s| (s.hwnd, s.config.clone())));
    if let Some((hwnd, cfg)) = info {
        let statuses = register_all_hotkeys(hwnd, &cfg.hotkeys);
        show_egui_window(hwnd, UiTab::Conflicts, cfg, statuses, current_pin_stats());
    }
}

fn process_egui_commands() {
    for cmd in pop_ui_commands() {
        match cmd {
            UiToHostCmd::ApplyConfig(new_cfg) => {
                let _ = set_start_with_windows(new_cfg.general.start_with_windows);
                enforce_history_cap(new_cfg.general.max_snip_history);
                let _ = new_cfg.save();
                sync_pin_config(&new_cfg);
                let res = APP.with(|a| {
                    let mut guard = a.borrow_mut();
                    let state = guard.as_mut()?;
                    let statuses = register_all_hotkeys(state.hwnd, &new_cfg.hotkeys);
                    state.config = new_cfg.clone();
                    Some(statuses)
                });
                if let Some(statuses) = res {
                    push_host_update(&new_cfg, statuses, current_pin_stats());
                }
            }
            UiToHostCmd::ToggleOverride(enable) => {
                let res = APP.with(|a| {
                    let mut guard = a.borrow_mut();
                    let state = guard.as_mut()?;
                    state.config.hotkeys.override_other_apps = enable;
                    let _ = state.config.save();
                    let statuses = register_all_hotkeys(state.hwnd, &state.config.hotkeys);
                    Some((state.config.clone(), statuses))
                });
                if let Some((cfg, statuses)) = res {
                    push_host_update(&cfg, statuses, current_pin_stats());
                }
            }
            UiToHostCmd::RescanHotkeys => {
                let res = APP.with(|a| {
                    let guard = a.borrow();
                    let state = guard.as_ref()?;
                    let statuses = register_all_hotkeys(state.hwnd, &state.config.hotkeys);
                    Some((state.config.clone(), statuses))
                });
                if let Some((cfg, statuses)) = res {
                    push_host_update(&cfg, statuses, current_pin_stats());
                }
            }
            UiToHostCmd::TriggerSnip => launch_snip(false, false),
            UiToHostCmd::TriggerDelayedSnip(s) => launch_delayed_snip(s),
            UiToHostCmd::TriggerPaste => {
                launch_paste();
                sync_egui_panel();
            }
            UiToHostCmd::PinTextCard(text) => {
                let cfg = APP.with(|a| a.borrow().as_ref().map(|s| s.config.clone()));
                if let Some(cfg) = cfg {
                    let img = render_text_card(
                        &text,
                        cfg.paste.text_font_size,
                        cfg.paste.text_fg_color,
                        cfg.paste.text_bg_color,
                        cfg.paste.text_max_width,
                    );
                    let mut pt = windows::Win32::Foundation::POINT::default();
                    unsafe {
                        let _ = windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt);
                    }
                    let px = pt.x - (img.width as i32 / 2);
                    let py = pt.y - (img.height as i32 / 2);
                    create_pin_from_image(img, px, py, &cfg);
                    sync_egui_panel();
                }
            }
            UiToHostCmd::TogglePinsVisibility => {
                toggle_hide_show_all_pins();
                sync_egui_panel();
            }
            UiToHostCmd::ToggleClickThrough => {
                let active = toggle_global_click_through();
                notify_tray(
                    "OpenSnipaste 鼠标穿透",
                    if active {
                        "已开启所有贴图鼠标穿透（再按 F4 关闭）"
                    } else {
                        "已关闭贴图鼠标穿透"
                    },
                );
                sync_egui_panel();
            }
            UiToHostCmd::DestroyAllPins => {
                destroy_all_pins();
                sync_egui_panel();
            }
            UiToHostCmd::SwitchPinGroup(g) => {
                APP.with(|a| {
                    if let Some(state) = a.borrow_mut().as_mut() {
                        state.config.paste.active_group = g.clone();
                        let _ = state.config.save();
                    }
                });
                switch_active_group(&g);
                sync_egui_panel();
            }
            UiToHostCmd::OpenQuickSaveDir => {
                let dir = APP.with(|a| {
                    a.borrow()
                        .as_ref()
                        .map(|s| s.config.output.quick_save_dir.clone())
                });
                if let Some(d) = dir {
                    open_folder_in_explorer(&d);
                }
            }
            UiToHostCmd::OpenConfigDir => {
                if let Some(parent) = AppConfig::config_path().parent() {
                    open_folder_in_explorer(&parent.to_string_lossy());
                }
            }
            UiToHostCmd::OpenHistoryDir => {
                open_folder_in_explorer(&history_dir().to_string_lossy());
            }
            UiToHostCmd::CopyHistoryItem(id) => {
                if let Some(img) = load_history_image(id) {
                    let _ = copy_image_to_clipboard(&img);
                }
            }
            UiToHostCmd::PinHistoryItem(id) => {
                let cfg = APP.with(|a| a.borrow().as_ref().map(|s| s.config.clone()));
                if let (Some(img), Some(cfg)) = (load_history_image(id), cfg) {
                    let mut pt = windows::Win32::Foundation::POINT::default();
                    unsafe {
                        let _ = windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt);
                    }
                    let px = (pt.x - img.width as i32 / 2).max(40);
                    let py = (pt.y - img.height as i32 / 2).max(40);
                    create_pin_from_image(img, px, py, &cfg);
                    sync_egui_panel();
                }
            }
            UiToHostCmd::OcrHistoryItem(id) => {
                if let Some(img) = load_history_image(id) {
                    launch_ocr_for_image(img);
                }
            }
            UiToHostCmd::SaveHistoryItem(id) => {
                let info = APP.with(|a| a.borrow().as_ref().map(|s| (s.hwnd, s.config.clone())));
                if let (Some(img), Some((hwnd, cfg))) = (load_history_image(id), info) {
                    if let Some(path) = open_save_image_dialog(hwnd, &cfg) {
                        let _ = img.save_to_path(&path, cfg.output.jpeg_quality);
                    }
                }
            }
            UiToHostCmd::DeleteHistoryItem(id) => {
                delete_history_item(id);
                notify_history_changed();
            }
            UiToHostCmd::ClearAllHistory => {
                clear_all_history();
                notify_history_changed();
            }
        }
    }
}

fn handle_tray_command(cmd: u32) {
    match cmd {
        CMD_SNIP => launch_snip(false, false),
        CMD_DELAYED_SNIP_3S => launch_delayed_snip(3),
        CMD_DELAYED_SNIP_5S => launch_delayed_snip(5),
        CMD_REPEAT_SNIP => launch_snip(false, true),
        CMD_PASTE => launch_paste(),
        CMD_HIDE_SHOW_PINS => toggle_hide_show_all_pins(),
        CMD_TOGGLE_CLICK_THROUGH => {
            let active = toggle_global_click_through();
            notify_tray(
                "OpenSnipaste 鼠标穿透",
                if active {
                    "已开启所有贴图鼠标穿透（再按 F4 或托盘菜单关闭）"
                } else {
                    "已关闭贴图鼠标穿透"
                },
            );
        }
        CMD_DESTROY_ALL_PINS => destroy_all_pins(),
        CMD_CONFLICT_PANEL => show_conflicts_ui(),
        CMD_HISTORY => show_history_ui(),
        CMD_PREFERENCES => show_preferences_ui(),
        CMD_OPEN_SAVE_DIR => {
            let dir = APP.with(|a| {
                a.borrow()
                    .as_ref()
                    .map(|s| s.config.output.quick_save_dir.clone())
            });
            if let Some(d) = dir {
                open_folder_in_explorer(&d);
            }
        }
        CMD_OPEN_CONFIG_DIR => {
            if let Some(parent) = AppConfig::config_path().parent() {
                open_folder_in_explorer(&parent.to_string_lossy());
            }
        }
        CMD_QUIT => unsafe {
            PostQuitMessage(0);
        },
        c if c >= CMD_GROUP_BASE && c < CMD_GROUP_BASE + 50 => {
            let idx = (c - CMD_GROUP_BASE) as usize;
            let grp = APP.with(|a| {
                let mut guard = a.borrow_mut();
                let state = guard.as_mut()?;
                let g = state.config.paste.groups.get(idx)?.clone();
                state.config.paste.active_group = g.clone();
                let _ = state.config.save();
                Some(g)
            });
            if let Some(g) = grp {
                switch_active_group(&g);
                notify_tray("OpenSnipaste 贴图分组", &format!("已切换到分组: {}", g));
            }
        }
        _ => {}
    }
}

unsafe extern "system" fn host_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        0x0053 => return LRESULT(1), // WM_HELP: suppress Windows Help
        WM_APP_UI_CMD => {
            process_egui_commands();
            return LRESULT(0);
        }
        WM_APP_HOTKEY => {
            dispatch_hotkey_id(wparam.0 as i32);
            return LRESULT(0);
        }
        WM_HOTKEY => {
            // Only handle WM_HOTKEY when LL override hook is disabled (avoids double firing)
            if !is_override_hook_active() {
                dispatch_hotkey_id(wparam.0 as i32);
            }
            return LRESULT(0);
        }
        WM_TIMER => {
            if wparam.0 == TIMER_DELAYED_SNIP {
                let _ = KillTimer(hwnd, TIMER_DELAYED_SNIP);
                launch_snip(false, false);
            }
            return LRESULT(0);
        }
        WM_TRAY_ICON => {
            let ev = (lparam.0 & 0xFFFF) as u32;
            const NIN_BALLOONUSERCLICK: u32 = 0x0405;
            if ev == NIN_BALLOONUSERCLICK && conflict_count() > 0 {
                show_conflicts_ui();
            } else if ev == WM_LBUTTONUP {
                let action = APP.with(|a| {
                    a.borrow()
                        .as_ref()
                        .map(|s| s.config.general.tray_left_click.clone())
                        .unwrap_or_else(|| "snip".to_string())
                });
                match action.as_str() {
                    "paste" => launch_paste(),
                    "toggle_pins" => toggle_hide_show_all_pins(),
                    _ => launch_snip(false, false),
                }
            } else if ev == WM_RBUTTONUP {
                let cfg = APP.with(|a| a.borrow().as_ref().map(|s| s.config.clone()));
                if let Some(cfg) = cfg {
                    let cmd = show_tray_menu(
                        hwnd,
                        &cfg,
                        pin_count(),
                        are_pins_hidden(),
                        is_click_through_active(),
                        conflict_count(),
                    );
                    if cmd != 0 {
                        handle_tray_command(cmd);
                    }
                }
            }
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
