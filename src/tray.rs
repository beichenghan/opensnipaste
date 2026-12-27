use crate::config::{to_wide, AppConfig};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIIF_INFO, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos, SetForegroundWindow,
    TrackPopupMenu, HICON, MF_CHECKED, MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP,
};

pub const WM_TRAY_ICON: u32 = WM_APP + 1;

pub const CMD_SNIP: u32 = 2001;
pub const CMD_DELAYED_SNIP_3S: u32 = 2002;
pub const CMD_DELAYED_SNIP_5S: u32 = 2003;
pub const CMD_REPEAT_SNIP: u32 = 2004;
pub const CMD_PASTE: u32 = 2005;
pub const CMD_HIDE_SHOW_PINS: u32 = 2006;
pub const CMD_TOGGLE_CLICK_THROUGH: u32 = 2007;
pub const CMD_DESTROY_ALL_PINS: u32 = 2008;
pub const CMD_PREFERENCES: u32 = 2009;
pub const CMD_OPEN_SAVE_DIR: u32 = 2010;
pub const CMD_OPEN_CONFIG_DIR: u32 = 2011;
pub const CMD_QUIT: u32 = 2012;
pub const CMD_CONFLICT_PANEL: u32 = 2013;
pub const CMD_HISTORY: u32 = 2014;
pub const CMD_GROUP_BASE: u32 = 2200; // 2200..2299 for pin groups

pub struct TrayIcon {
    hwnd: HWND,
    hicon: HICON,
    added: bool,
}

impl TrayIcon {
    pub fn new(hwnd: HWND, hicon: HICON, tooltip: &str) -> Self {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY_ICON,
            hIcon: hicon,
            ..Default::default()
        };
        copy_wide_slice(&mut nid.szTip, tooltip);
        let added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() };
        Self { hwnd, hicon, added }
    }

    pub fn show_balloon(&self, title: &str, body: &str) {
        if !self.added {
            return;
        }
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            uFlags: NIF_INFO,
            dwInfoFlags: NIIF_INFO,
            ..Default::default()
        };
        copy_wide_slice(&mut nid.szInfoTitle, title);
        copy_wide_slice(&mut nid.szInfo, body);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        if self.added {
            let nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: 1,
                ..Default::default()
            };
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
        }
        if !self.hicon.is_invalid() {
            unsafe {
                let _ = DestroyIcon(self.hicon);
            }
        }
    }
}

fn copy_wide_slice(dst: &mut [u16], text: &str) {
    dst.fill(0);
    for (i, ch) in text.encode_utf16().take(dst.len().saturating_sub(1)).enumerate() {
        dst[i] = ch;
    }
}

pub fn show_tray_menu(
    hwnd: HWND,
    cfg: &AppConfig,
    pin_count: usize,
    pins_hidden: bool,
    click_through: bool,
    conflict_cnt: usize,
) -> u32 {
    let zh = cfg.is_zh();
    unsafe {
        let Ok(hmenu) = CreatePopupMenu() else {
            return 0;
        };
        let add = |id: u32, label: &str, checked: bool| {
            let w = to_wide(label);
            let flags = MF_STRING | if checked { MF_CHECKED } else { MF_UNCHECKED };
            let _ = AppendMenuW(hmenu, flags, id as usize, PCWSTR(w.as_ptr()));
        };
        let sep = || {
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
        };

        add(
            CMD_SNIP,
            &if zh {
                format!("截屏\t{}", cfg.hotkeys.snip)
            } else {
                format!("Snip\t{}", cfg.hotkeys.snip)
            },
            false,
        );
        add(
            CMD_DELAYED_SNIP_3S,
            if zh { "延时截屏 (3秒)" } else { "Delayed Snip (3s)" },
            false,
        );
        add(
            CMD_DELAYED_SNIP_5S,
            if zh { "延时截屏 (5秒)" } else { "Delayed Snip (5s)" },
            false,
        );
        add(
            CMD_REPEAT_SNIP,
            &if zh {
                format!("重复上次截屏\t{}", cfg.hotkeys.repeat_last_snip)
            } else {
                format!("Repeat Last Snip\t{}", cfg.hotkeys.repeat_last_snip)
            },
            false,
        );
        add(
            CMD_PASTE,
            &if zh {
                format!("贴图 (剪贴板)\t{}", cfg.hotkeys.paste)
            } else {
                format!("Paste / Pin\t{}", cfg.hotkeys.paste)
            },
            false,
        );

        sep();

        let toggle_label = if pins_hidden {
            if zh {
                format!("显示所有贴图 ({})\t{}", pin_count, cfg.hotkeys.hide_show_pins)
            } else {
                format!("Show All Pins ({})\t{}", pin_count, cfg.hotkeys.hide_show_pins)
            }
        } else if zh {
            format!("隐藏所有贴图 ({})\t{}", pin_count, cfg.hotkeys.hide_show_pins)
        } else {
            format!("Hide All Pins ({})\t{}", pin_count, cfg.hotkeys.hide_show_pins)
        };
        add(CMD_HIDE_SHOW_PINS, &toggle_label, pins_hidden);

        add(
            CMD_TOGGLE_CLICK_THROUGH,
            &if zh {
                format!("贴图鼠标穿透\t{}", cfg.hotkeys.toggle_click_through)
            } else {
                format!("Mouse Click-Through\t{}", cfg.hotkeys.toggle_click_through)
            },
            click_through,
        );

        // Pin Groups Submenu
        if let Ok(hsub) = CreatePopupMenu() {
            for (i, grp) in cfg.paste.groups.iter().enumerate().take(50) {
                let w = to_wide(grp);
                let flags = MF_STRING
                    | if grp == &cfg.paste.active_group {
                        MF_CHECKED
                    } else {
                        MF_UNCHECKED
                    };
                let _ = AppendMenuW(
                    hsub,
                    flags,
                    (CMD_GROUP_BASE as usize) + i,
                    PCWSTR(w.as_ptr()),
                );
            }
            let grp_title = to_wide(if zh { "切换贴图分组" } else { "Pin Groups" });
            let _ = AppendMenuW(hmenu, MF_POPUP, hsub.0 as usize, PCWSTR(grp_title.as_ptr()));
        }

        add(
            CMD_DESTROY_ALL_PINS,
            if zh { "销毁所有贴图" } else { "Destroy All Pins" },
            false,
        );

        sep();

        let conflict_lbl = if conflict_cnt > 0 {
            if zh {
                format!("⚠ 快捷键冲突查看 ({} 个冲突)...", conflict_cnt)
            } else {
                format!("⚠ Hotkey Conflicts ({})...", conflict_cnt)
            }
        } else if zh {
            "快捷键冲突查看 / 覆盖管理...".to_string()
        } else {
            "Hotkey Conflict Inspector...".to_string()
        };
        add(CMD_CONFLICT_PANEL, &conflict_lbl, false);

        add(
            CMD_HISTORY,
            if zh { "历史记录 (最近20张)..." } else { "Screenshot History..." },
            false,
        );

        add(
            CMD_PREFERENCES,
            if zh { "首选项..." } else { "Preferences..." },
            false,
        );
        add(
            CMD_OPEN_SAVE_DIR,
            if zh { "打开快速保存目录" } else { "Open Quick Save Folder" },
            false,
        );
        add(
            CMD_OPEN_CONFIG_DIR,
            if zh { "打开配置文件目录" } else { "Open Config Folder" },
            false,
        );

        sep();

        add(CMD_QUIT, if zh { "退出 OpenSnipaste" } else { "Quit" }, false);

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            hmenu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        );
        let _ = DestroyMenu(hmenu);
        cmd.0 as u32
    }
}
