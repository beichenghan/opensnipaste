use crate::clipboard::copy_text_to_clipboard;
use crate::config::{to_wide, AppConfig};
use crate::history::{list_history_thumbnails, HistoryThumbnail};
use crate::hotkeys::{
    live_probe_conflict, ConflictConfidence, ConflictProgramInfo, HotkeyEntryStatus,
};
use crate::ocr::{
    available_ocr_languages, format_ocr_lines, recognize_image, OcrFilterLevel, OcrLayoutMode,
    OcrLayoutOptions, OcrLine, OcrResult,
};
use crate::render::RgbaImage;
use eframe::egui::{self, Color32, FontData, FontDefinitions, FontFamily, RichText, Rounding, Stroke, Vec2};
use once_cell::sync::Lazy;
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumThreadWindows, GetClassNameW, PostMessageW, SetForegroundWindow, SetWindowPos, ShowWindow,
    HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_RESTORE, SW_SHOW,
    SW_SHOWNORMAL, WM_APP,
};

pub const WM_APP_UI_CMD: u32 = WM_APP + 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowMode {
    Settings,
    OcrPopup,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiTab {
    General,
    History,
    Conflicts,
    Snip,
    Output,
    Paste,
    Cheatsheet,
}

#[derive(Debug, Clone)]
pub enum UiToHostCmd {
    ApplyConfig(AppConfig),
    ToggleOverride(bool),
    RescanHotkeys,
    TriggerSnip,
    TriggerDelayedSnip(u32),
    TriggerPaste,
    PinTextCard(String),
    TogglePinsVisibility,
    ToggleClickThrough,
    DestroyAllPins,
    SwitchPinGroup(String),
    OpenQuickSaveDir,
    OpenConfigDir,
    OpenHistoryDir,
    CopyHistoryItem(u64),
    PinHistoryItem(u64),
    OcrHistoryItem(u64),
    SaveHistoryItem(u64),
    DeleteHistoryItem(u64),
    ClearAllHistory,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PinStats {
    pub count: usize,
    pub hidden: bool,
    pub click_through: bool,
}

struct UiBridge {
    host_hwnd_raw: isize,
    egui_hwnd_raw: isize,
    thread_started: bool,
    egui_ctx: Option<egui::Context>,
    pending_window_mode: Option<WindowMode>,
    pending_show_tab: Option<UiTab>,
    latest_config: Option<AppConfig>,
    latest_statuses: Option<Vec<HotkeyEntryStatus>>,
    pin_stats: PinStats,
    to_host: VecDeque<UiToHostCmd>,
    probe_result: Option<(i32, String, Option<ConflictProgramInfo>)>,
    ocr_pending_image: Option<RgbaImage>,
    ocr_completed: Option<Result<OcrResult, String>>,
    ocr_busy: bool,
    history_dirty: bool,
}

impl Default for UiBridge {
    fn default() -> Self {
        Self {
            host_hwnd_raw: 0,
            egui_hwnd_raw: 0,
            thread_started: false,
            egui_ctx: None,
            pending_window_mode: None,
            pending_show_tab: None,
            latest_config: None,
            latest_statuses: None,
            pin_stats: PinStats::default(),
            to_host: VecDeque::new(),
            probe_result: None,
            ocr_pending_image: None,
            ocr_completed: None,
            ocr_busy: false,
            history_dirty: true,
        }
    }
}

static UI_BRIDGE: Lazy<Mutex<UiBridge>> = Lazy::new(|| Mutex::new(UiBridge::default()));
static SHOULD_EXIT: AtomicBool = AtomicBool::new(false);

pub fn pop_ui_commands() -> Vec<UiToHostCmd> {
    if let Ok(mut b) = UI_BRIDGE.lock() {
        b.to_host.drain(..).collect()
    } else {
        Vec::new()
    }
}

pub fn push_host_update(cfg: &AppConfig, statuses: Vec<HotkeyEntryStatus>, stats: PinStats) {
    let ctx_opt = if let Ok(mut b) = UI_BRIDGE.lock() {
        b.latest_config = Some(cfg.clone());
        b.latest_statuses = Some(statuses);
        b.pin_stats = stats;
        b.egui_ctx.clone()
    } else {
        None
    };
    if let Some(ctx) = ctx_opt {
        ctx.request_repaint();
    }
}

pub fn shutdown_egui_window() {
    SHOULD_EXIT.store(true, Ordering::SeqCst);
    let ctx_opt = UI_BRIDGE.lock().ok().and_then(|b| b.egui_ctx.clone());
    if let Some(ctx) = ctx_opt {
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        ctx.request_repaint();
    }
}

pub fn notify_history_changed() {
    let ctx_opt = if let Ok(mut b) = UI_BRIDGE.lock() {
        b.history_dirty = true;
        b.egui_ctx.clone()
    } else {
        None
    };
    if let Some(ctx) = ctx_opt {
        ctx.request_repaint();
    }
}

pub fn open_ocr_popup_for_image(
    host_hwnd: HWND,
    img: RgbaImage,
    cfg: AppConfig,
    statuses: Vec<HotkeyEntryStatus>,
    stats: PinStats,
) {
    if let Ok(mut b) = UI_BRIDGE.lock() {
        b.ocr_pending_image = Some(img.clone());
        b.ocr_completed = None;
        b.ocr_busy = true;
    }
    show_egui_window_mode(
        host_hwnd,
        WindowMode::OcrPopup,
        UiTab::General,
        cfg.clone(),
        statuses,
        stats,
    );
    spawn_ocr_worker(img, cfg.ocr);
}

unsafe extern "system" fn find_winit_hwnd_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let out = &mut *(lparam.0 as *mut isize);
    let mut cls = [0u16; 64];
    let len = GetClassNameW(hwnd, &mut cls) as usize;
    if len > 0 {
        let name = String::from_utf16_lossy(&cls[..len]);
        if name == "Window Class" {
            *out = hwnd.0 as isize;
            return BOOL(0);
        }
    }
    BOOL(1)
}

fn capture_current_thread_winit_hwnd() -> isize {
    let mut found: isize = 0;
    unsafe {
        let tid = GetCurrentThreadId();
        let _ = EnumThreadWindows(
            tid,
            Some(find_winit_hwnd_cb),
            LPARAM(&mut found as *mut isize as isize),
        );
    }
    found
}

fn wake_and_bring_egui_to_front(keep_topmost: bool) {
    let (hwnd_raw, ctx_opt) = if let Ok(b) = UI_BRIDGE.lock() {
        (b.egui_hwnd_raw, b.egui_ctx.clone())
    } else {
        (0, None)
    };
    if hwnd_raw != 0 {
        unsafe {
            let hw = HWND(hwnd_raw as *mut _);
            let _ = ShowWindow(hw, SW_RESTORE);
            let _ = ShowWindow(hw, SW_SHOW);
            let _ = SetWindowPos(
                hw,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
            if !keep_topmost {
                let _ = SetWindowPos(
                    hw,
                    HWND_NOTOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                );
            }
            let _ = SetForegroundWindow(hw);
        }
    }
    if let Some(ctx) = ctx_opt {
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        ctx.request_repaint();
    }
}

fn spawn_ocr_worker(img: RgbaImage, ocr_cfg: crate::config::OcrConfig) {
    if let Ok(mut b) = UI_BRIDGE.lock() {
        b.ocr_busy = true;
        b.ocr_completed = None;
    }
    std::thread::spawn(move || {
        let res = recognize_image(&img, &ocr_cfg);
        if let Ok(mut b) = UI_BRIDGE.lock() {
            b.ocr_busy = false;
            b.ocr_completed = Some(res);
        }
        wake_and_bring_egui_to_front(true);
    });
}

pub fn show_egui_window(
    host_hwnd: HWND,
    tab: UiTab,
    cfg: AppConfig,
    statuses: Vec<HotkeyEntryStatus>,
    stats: PinStats,
) {
    show_egui_window_mode(host_hwnd, WindowMode::Settings, tab, cfg, statuses, stats);
}

fn show_egui_window_mode(
    host_hwnd: HWND,
    mode: WindowMode,
    tab: UiTab,
    cfg: AppConfig,
    statuses: Vec<HotkeyEntryStatus>,
    stats: PinStats,
) {
    let (need_spawn, existing_ctx) = {
        let mut b = UI_BRIDGE.lock().unwrap();
        b.host_hwnd_raw = host_hwnd.0 as isize;
        b.latest_config = Some(cfg.clone());
        b.latest_statuses = Some(statuses.clone());
        b.pin_stats = stats;
        b.pending_window_mode = Some(mode);
        b.pending_show_tab = Some(tab);
        if tab == UiTab::History {
            b.history_dirty = true;
        }
        if !b.thread_started {
            b.thread_started = true;
            (true, None)
        } else {
            (false, b.egui_ctx.clone())
        }
    };

    if need_spawn {
        let _ = std::thread::Builder::new()
            .name("opensnipaste-egui-ui".to_string())
            .spawn(move || {
                let icon = build_egui_icon();
                let (init_title, init_size) = match mode {
                    WindowMode::OcrPopup => ("图片转文字 (OCR) - OpenSnipaste", [920.0, 610.0]),
                    WindowMode::Settings => ("OpenSnipaste 设置", [980.0, 650.0]),
                };
                let mut viewport = egui::ViewportBuilder::default()
                    .with_title(init_title)
                    .with_inner_size(init_size)
                    .with_min_inner_size([680.0, 460.0])
                    .with_window_level(if mode == WindowMode::OcrPopup {
                        egui::WindowLevel::AlwaysOnTop
                    } else {
                        egui::WindowLevel::Normal
                    });
                if let Some(ic) = icon {
                    viewport = viewport.with_icon(ic);
                }

                let native_options = eframe::NativeOptions {
                    viewport,
                    event_loop_builder: Some(Box::new(|builder| {
                        use winit::platform::windows::EventLoopBuilderExtWindows;
                        builder.with_any_thread(true);
                    })),
                    ..Default::default()
                };

                let _ = eframe::run_native(
                    "OpenSnipaste",
                    native_options,
                    Box::new(move |cc| {
                        setup_cjk_fonts(&cc.egui_ctx);
                        let hw = capture_current_thread_winit_hwnd();
                        if let Ok(mut b) = UI_BRIDGE.lock() {
                            b.egui_ctx = Some(cc.egui_ctx.clone());
                            if hw != 0 {
                                b.egui_hwnd_raw = hw;
                            }
                        }
                        if hw != 0 {
                            wake_and_bring_egui_to_front(mode == WindowMode::OcrPopup);
                        }
                        Ok(Box::new(OpenSnipasteUiApp::new(
                            cfg, statuses, stats, mode, tab,
                        )))
                    }),
                );

                if let Ok(mut b) = UI_BRIDGE.lock() {
                    b.thread_started = false;
                    b.egui_hwnd_raw = 0;
                    b.egui_ctx = None;
                }
            });
    } else if existing_ctx.is_some() {
        wake_and_bring_egui_to_front(mode == WindowMode::OcrPopup);
    }
}

fn send_cmd_to_host(cmd: UiToHostCmd) {
    let hwnd_raw = if let Ok(mut b) = UI_BRIDGE.lock() {
        b.to_host.push_back(cmd);
        b.host_hwnd_raw
    } else {
        0
    };
    if hwnd_raw != 0 {
        unsafe {
            let _ = PostMessageW(
                HWND(hwnd_raw as *mut _),
                WM_APP_UI_CMD,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

fn build_egui_icon() -> Option<egui::IconData> {
    let size = 32u32;
    let mut pm = tiny_skia::Pixmap::new(size, size)?;
    crate::render::fill_rounded_rect(&mut pm, 1.0, 1.0, 30.0, 30.0, 7.0, [24, 144, 255, 255]);
    crate::render::stroke_rounded_rect(&mut pm, 7.0, 7.0, 18.0, 18.0, 2.0, [255, 255, 255, 255], 2.2);
    crate::render::fill_circle(&mut pm, 16.0, 16.0, 4.2, [255, 210, 60, 255]);
    let img = crate::render::RgbaImage::from_pixmap(&pm);
    Some(egui::IconData {
        rgba: img.data,
        width: size,
        height: size,
    })
}

fn setup_cjk_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let win_dir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".to_string());
    // Prefer pure .ttf CJK fonts (DengXian / SimHei) and fallback to msyh.ttc index 0
    let candidates = ["Deng.ttf", "simhei.ttf", "msyh.ttc"];
    for name in candidates {
        let p = Path::new(&win_dir).join("Fonts").join(name);
        if let Ok(bytes) = std::fs::read(&p) {
            let mut fd = FontData::from_owned(bytes);
            fd.index = 0;
            fonts.font_data.insert("cjk_sys".to_owned(), fd);
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .insert(0, "cjk_sys".to_owned());
            fonts
                .families
                .entry(FontFamily::Monospace)
                .or_default()
                .push("cjk_sys".to_owned());
            break;
        }
    }
    ctx.set_fonts(fonts);
}

fn open_exe_in_explorer(exe_path: &str) {
    if exe_path.is_empty() {
        return;
    }
    let op = to_wide("open");
    let explorer = to_wide("explorer.exe");
    let args = to_wide(&format!("/select,\"{}\"", exe_path));
    unsafe {
        ShellExecuteW(
            HWND(std::ptr::null_mut()),
            PCWSTR(op.as_ptr()),
            PCWSTR(explorer.as_ptr()),
            PCWSTR(args.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

struct OpenSnipasteUiApp {
    config: AppConfig,
    statuses: Vec<HotkeyEntryStatus>,
    pin_stats: PinStats,
    window_mode: WindowMode,
    active_tab: UiTab,
    selected_hotkey_idx: usize,
    new_group_name: String,
    status_toast: Option<(String, std::time::Instant)>,
    probing_hotkey_id: Option<i32>,
    last_probe_banner: Option<String>,
    dirty: bool,
    // Built-in OCR standalone popup state
    ocr_source_image: Option<RgbaImage>,
    ocr_image_texture: Option<egui::TextureHandle>,
    ocr_image_zoom: f32, // 0.0 = fit to panel, >0.0 = explicit scale factor
    ocr_busy: bool,
    ocr_result: Option<OcrResult>,
    ocr_error: Option<String>,
    ocr_lines: Vec<OcrLine>,
    ocr_layout: OcrLayoutOptions,
    ocr_output_text: String,
    ocr_manual_edited: bool,
    ocr_languages: Vec<(String, String)>,
    // Screenshot History state (last 20)
    history_items: Vec<HistoryThumbnail>,
    history_textures: HashMap<u64, egui::TextureHandle>,
    history_loaded: bool,
}

impl OpenSnipasteUiApp {
    fn new(
        config: AppConfig,
        statuses: Vec<HotkeyEntryStatus>,
        pin_stats: PinStats,
        window_mode: WindowMode,
        active_tab: UiTab,
    ) -> Self {
        Self {
            config,
            statuses,
            pin_stats,
            window_mode,
            active_tab,
            selected_hotkey_idx: 0,
            new_group_name: String::new(),
            status_toast: None,
            probing_hotkey_id: None,
            last_probe_banner: None,
            dirty: false,
            ocr_source_image: None,
            ocr_image_texture: None,
            ocr_image_zoom: 0.0,
            ocr_busy: false,
            ocr_result: None,
            ocr_error: None,
            ocr_lines: Vec::new(),
            ocr_layout: OcrLayoutOptions::default(),
            ocr_output_text: String::new(),
            ocr_manual_edited: false,
            ocr_languages: available_ocr_languages(),
            history_items: Vec::new(),
            history_textures: HashMap::new(),
            history_loaded: false,
        }
    }

    fn reload_history(&mut self, ctx: &egui::Context) {
        let items = list_history_thumbnails();
        let valid_ids: std::collections::HashSet<u64> =
            items.iter().map(|it| it.record.id).collect();
        self.history_textures.retain(|id, _| valid_ids.contains(id));
        for it in &items {
            if !self.history_textures.contains_key(&it.record.id) {
                let color_img = egui::ColorImage::from_rgba_unmultiplied(
                    [it.thumb_w as usize, it.thumb_h as usize],
                    &it.thumb_rgba,
                );
                let tex = ctx.load_texture(
                    format!("hist_{}", it.record.id),
                    color_img,
                    egui::TextureOptions::LINEAR,
                );
                self.history_textures.insert(it.record.id, tex);
            }
        }
        self.history_items = items;
        self.history_loaded = true;
    }

    fn rebuild_ocr_output(&mut self) {
        self.ocr_output_text = format_ocr_lines(&self.ocr_lines, &self.ocr_layout);
        self.ocr_manual_edited = false;
    }

    fn zh(&self) -> bool {
        self.config.is_zh()
    }

    fn set_toast(&mut self, msg: impl Into<String>) {
        self.status_toast = Some((msg.into(), std::time::Instant::now()));
    }

    fn apply_theme(&self, ctx: &egui::Context) {
        let mut visuals = if self.config.general.theme_mode == "light" {
            egui::Visuals::light()
        } else {
            egui::Visuals::dark()
        };
        let ac = self.config.general.theme_accent;
        let accent = Color32::from_rgb(ac[0], ac[1], ac[2]);
        visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(ac[0], ac[1], ac[2], 70);
        visuals.selection.stroke = Stroke::new(1.5_f32, accent);
        visuals.widgets.active.bg_fill = accent;
        visuals.window_rounding = Rounding::same(10.0);
        ctx.set_visuals(visuals);
    }

    fn sync_from_bridge(&mut self, ctx: &egui::Context) {
        let mut should_show = false;
        let mut mode_switched: Option<WindowMode> = None;
        let mut need_reload_history = false;

        let mut new_ocr_img: Option<RgbaImage> = None;
        if let Ok(mut b) = UI_BRIDGE.lock() {
            if b.egui_hwnd_raw == 0 {
                let hw = capture_current_thread_winit_hwnd();
                if hw != 0 {
                    b.egui_hwnd_raw = hw;
                }
            }
            if let Some(m) = b.pending_window_mode.take() {
                if self.window_mode != m {
                    self.window_mode = m;
                    mode_switched = Some(m);
                }
                should_show = true;
            }
            if let Some(tab) = b.pending_show_tab.take() {
                self.active_tab = tab;
                should_show = true;
            }
            if b.history_dirty {
                b.history_dirty = false;
                need_reload_history = true;
            }
            if !self.dirty {
                if let Some(cfg) = b.latest_config.take() {
                    self.config = cfg;
                }
            } else {
                // Keep unsaved user edits intact unless only statuses updated
                b.latest_config.take();
            }
            if let Some(st) = b.latest_statuses.take() {
                self.statuses = st;
            }
            self.pin_stats = b.pin_stats;

            if let Some((hk_id, spec, res)) = b.probe_result.take() {
                self.probing_hotkey_id = None;
                if let Some(info) = res {
                    self.last_probe_banner = Some(format!(
                        "🎯 已实测确认 {} 被 {} (PID: {}) 占用！路径: {}",
                        spec,
                        info.process_name,
                        info.pid,
                        if info.exe_path.is_empty() {
                            "(受保护)"
                        } else {
                            &info.exe_path
                        }
                    ));
                    if let Some(row) = self.statuses.iter_mut().find(|s| s.id == hk_id) {
                        row.conflicts.retain(|c| c.pid != info.pid);
                        row.conflicts.insert(0, info);
                    }
                } else {
                    self.last_probe_banner = Some(format!(
                        "ℹ 已临时放行 {} 并监测 450ms，未检测到新弹出窗口（可能为静默后台热键，本软件底层钩子已正常覆盖）。",
                        spec
                    ));
                }
            }

            if let Some(img) = b.ocr_pending_image.take() {
                new_ocr_img = Some(img.clone());
                self.ocr_source_image = Some(img);
                self.ocr_image_zoom = 0.0;
                self.ocr_result = None;
                self.ocr_error = None;
                self.ocr_lines.clear();
                self.ocr_output_text.clear();
                self.ocr_busy = true;
            }
            self.ocr_busy = b.ocr_busy;
            if let Some(res) = b.ocr_completed.take() {
                self.ocr_busy = false;
                match res {
                    Ok(r) => {
                        self.ocr_lines = r.lines.clone();
                        self.ocr_result = Some(r);
                        self.ocr_error = None;
                        self.ocr_output_text = format_ocr_lines(&self.ocr_lines, &self.ocr_layout);
                        self.ocr_manual_edited = false;
                    }
                    Err(e) => {
                        self.ocr_error = Some(e);
                    }
                }
            }
        }

        if let Some(img) = new_ocr_img {
            let color_img = egui::ColorImage::from_rgba_unmultiplied(
                [img.width as usize, img.height as usize],
                &img.data,
            );
            self.ocr_image_texture = Some(ctx.load_texture(
                "ocr_source_preview",
                color_img,
                egui::TextureOptions::LINEAR,
            ));
        }

        if need_reload_history
            || (!self.history_loaded
                && self.window_mode == WindowMode::Settings
                && self.active_tab == UiTab::History)
        {
            self.reload_history(ctx);
        }

        if let Some(m) = mode_switched {
            match m {
                WindowMode::OcrPopup => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Title(
                        "图片转文字 (OCR) - OpenSnipaste".to_string(),
                    ));
                    ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(Vec2::new(920.0, 610.0)));
                    ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                        egui::WindowLevel::AlwaysOnTop,
                    ));
                }
                WindowMode::Settings => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Title(
                        "OpenSnipaste 设置".to_string(),
                    ));
                    ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(Vec2::new(980.0, 650.0)));
                    ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                        egui::WindowLevel::Normal,
                    ));
                }
            }
        }
        if should_show {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
    }

    fn trigger_live_probe(&mut self, hk_id: i32, spec: String, ctx: egui::Context) {
        if self.probing_hotkey_id.is_some() {
            return;
        }
        self.probing_hotkey_id = Some(hk_id);
        self.last_probe_banner = Some(format!("⏳ 正在实测定位 {} 的冲突进程（请勿移动焦点）...", spec));
        std::thread::spawn(move || {
            let res = live_probe_conflict(hk_id);
            if let Ok(mut b) = UI_BRIDGE.lock() {
                b.probe_result = Some((hk_id, spec, res));
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            ctx.request_repaint();
        });
    }
}

impl eframe::App for OpenSnipasteUiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Hide instead of closing so the persistent egui thread stays alive for instant reopen
        if ctx.input(|i| i.viewport().close_requested()) && !SHOULD_EXIT.load(Ordering::Acquire) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            return;
        }

        self.sync_from_bridge(ctx);
        self.apply_theme(ctx);

        // Standalone OCR Result Popup Mode (NO settings sidebar!)
        if self.window_mode == WindowMode::OcrPopup {
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                return;
            }
            egui::CentralPanel::default().show(ctx, |ui| {
                if let Some((msg, at)) = &self.status_toast {
                    if at.elapsed().as_secs() < 3 {
                        egui::Frame::none()
                            .fill(Color32::from_rgba_unmultiplied(38, 166, 91, 45))
                            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(46, 196, 100)))
                            .rounding(Rounding::same(6.0))
                            .inner_margin(egui::Margin::symmetric(12.0, 6.0))
                            .show(ui, |ui| {
                                ui.label(RichText::new(msg).strong());
                            });
                        ui.add_space(6.0);
                    } else {
                        self.status_toast = None;
                    }
                }
                egui::ScrollArea::vertical()
                    .auto_shrink([false; 2])
                    .show(ui, |ui| {
                        self.ui_ocr_popup(ui, ctx);
                    });
            });
            return;
        }

        let zh = self.zh();
        let ac = self.config.general.theme_accent;
        let accent = Color32::from_rgb(ac[0], ac[1], ac[2]);
        let conflict_cnt = self.statuses.iter().filter(|s| s.conflict_detected).count();

        // ---------------- Left Navigation Sidebar (Settings Mode Only) ----------------
        egui::SidePanel::left("nav_sidebar")
            .resizable(false)
            .exact_width(205.0)
            .show(ctx, |ui| {
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.add_space(8.0);
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("OpenSnipaste")
                                .size(20.0)
                                .strong()
                                .color(accent),
                        );
                        ui.label(
                            RichText::new("Rust Native · egui UI")
                                .size(11.5)
                                .weak(),
                        );
                    });
                });
                ui.add_space(12.0);
                ui.separator();
                ui.add_space(8.0);

                let nav_items: &[(UiTab, &str, &str)] = &[
                    (UiTab::General, "⚙  常规与快捷操作", "⚙  General"),
                    (UiTab::History, "📜  历史记录", "📜  History"),
                    (UiTab::Conflicts, "⚡  快捷键与冲突", "⚡  Hotkeys & Conflicts"),
                    (UiTab::Snip, "✂  截屏设置", "✂  Snip"),
                    (UiTab::Output, "💾  输出与保存", "💾  Output"),
                    (UiTab::Paste, "📌  贴图与分组", "📌  Paste & Groups"),
                    (UiTab::Cheatsheet, "⌨  快捷键速查", "⌨  Cheatsheet"),
                ];

                for &(tab, lbl_zh, lbl_en) in nav_items {
                    let selected = self.active_tab == tab;
                    let text = if zh { lbl_zh } else { lbl_en };
                    ui.horizontal(|ui| {
                        let btn = egui::SelectableLabel::new(
                            selected,
                            RichText::new(text).size(14.0),
                        );
                        if ui.add_sized([165.0, 32.0], btn).clicked() {
                            self.active_tab = tab;
                            if tab == UiTab::Conflicts {
                                send_cmd_to_host(UiToHostCmd::RescanHotkeys);
                            } else if tab == UiTab::History {
                                self.reload_history(ctx);
                            }
                        }
                        if tab == UiTab::History && !self.history_items.is_empty() {
                            egui::Frame::none()
                                .fill(Color32::from_gray(75))
                                .rounding(Rounding::same(8.0))
                                .inner_margin(egui::Margin::symmetric(6.0, 2.0))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(self.history_items.len().to_string())
                                            .size(11.0)
                                            .color(Color32::WHITE),
                                    );
                                });
                        } else if tab == UiTab::Conflicts && conflict_cnt > 0 {
                            let badge_color = if self.config.hotkeys.override_other_apps {
                                Color32::from_rgb(32, 150, 243)
                            } else {
                                Color32::from_rgb(230, 68, 68)
                            };
                            egui::Frame::none()
                                .fill(badge_color)
                                .rounding(Rounding::same(8.0))
                                .inner_margin(egui::Margin::symmetric(6.0, 2.0))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(conflict_cnt.to_string())
                                            .size(11.0)
                                            .strong()
                                            .color(Color32::WHITE),
                                    );
                                });
                        }
                    });
                    ui.add_space(2.0);
                }

                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    ui.add_space(10.0);
                    let save_text = if self.dirty {
                        if zh { "💾 保存并应用 *" } else { "💾 Save & Apply *" }
                    } else if zh {
                        "💾 保存并应用"
                    } else {
                        "💾 Save & Apply"
                    };
                    let save_btn = egui::Button::new(
                        RichText::new(save_text).size(13.5).color(Color32::WHITE).strong(),
                    )
                    .fill(accent)
                    .rounding(Rounding::same(6.0));
                    if ui.add_sized([184.0, 34.0], save_btn).clicked() {
                        self.dirty = false;
                        send_cmd_to_host(UiToHostCmd::ApplyConfig(self.config.clone()));
                        self.set_toast(if zh {
                            "✓ 配置已保存并立即生效！"
                        } else {
                            "✓ Settings saved and applied!"
                        });
                    }

                    ui.add_space(6.0);
                    let is_dark = self.config.general.theme_mode != "light";
                    let theme_lbl = if is_dark {
                        if zh { "☀ 切换浅色主题" } else { "☀ Light Theme" }
                    } else if zh {
                        "🌙 切换深色主题"
                    } else {
                        "🌙 Dark Theme"
                    };
                    if ui.add_sized([184.0, 28.0], egui::Button::new(theme_lbl)).clicked() {
                        self.config.general.theme_mode = if is_dark {
                            "light".to_string()
                        } else {
                            "dark".to_string()
                        };
                        self.dirty = true;
                    }

                    ui.add_space(6.0);
                    ui.separator();
                    ui.label(
                        RichText::new(if zh {
                            format!("当前贴图: {} 个", self.pin_stats.count)
                        } else {
                            format!("Active Pins: {}", self.pin_stats.count)
                        })
                        .size(12.0)
                        .weak(),
                    );
                });
            });

        // ---------------- Main Content Panel ----------------
        egui::CentralPanel::default().show(ctx, |ui| {
            // Toast notification banner at top
            if let Some((msg, at)) = &self.status_toast {
                if at.elapsed().as_secs() < 4 {
                    egui::Frame::none()
                        .fill(Color32::from_rgba_unmultiplied(38, 166, 91, 45))
                        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(46, 196, 100)))
                        .rounding(Rounding::same(6.0))
                        .inner_margin(egui::Margin::symmetric(12.0, 7.0))
                        .show(ui, |ui| {
                            ui.label(RichText::new(msg).strong());
                        });
                    ui.add_space(8.0);
                } else {
                    self.status_toast = None;
                }
            }

            egui::ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
                match self.active_tab {
                    UiTab::General => self.ui_general(ui, ctx),
                    UiTab::History => self.ui_history(ui, ctx),
                    UiTab::Conflicts => self.ui_conflicts(ui, ctx),
                    UiTab::Snip => self.ui_snip(ui),
                    UiTab::Output => self.ui_output(ui),
                    UiTab::Paste => self.ui_paste(ui),
                    UiTab::Cheatsheet => self.ui_cheatsheet(ui),
                }
            });
        });
    }
}

impl OpenSnipasteUiApp {
    fn section_card(ui: &mut egui::Ui, title: &str, add_contents: impl FnOnce(&mut egui::Ui)) {
        egui::Frame::group(ui.style())
            .rounding(Rounding::same(8.0))
            .inner_margin(egui::Margin::same(14.0))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(RichText::new(title).size(15.0).strong());
                ui.add_space(8.0);
                add_contents(ui);
            });
        ui.add_space(10.0);
    }

    fn ui_general(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let zh = self.zh();
        ui.heading(if zh { "常规与快捷操作" } else { "General & Quick Actions" });
        ui.add_space(10.0);

        Self::section_card(ui, if zh { "快捷操作" } else { "Quick Actions" }, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.add_sized([130.0, 34.0], egui::Button::new(if zh { "✂ 立即截屏 (F1)" } else { "✂ Snip (F1)" })).clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                    send_cmd_to_host(UiToHostCmd::TriggerSnip);
                }
                if ui.add_sized([140.0, 34.0], egui::Button::new(if zh { "⏱ 延时截屏 (3秒)" } else { "⏱ Delayed (3s)" })).clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                    send_cmd_to_host(UiToHostCmd::TriggerDelayedSnip(3));
                }
                if ui.add_sized([145.0, 34.0], egui::Button::new(if zh { "📌 剪贴板贴图 (F3)" } else { "📌 Paste/Pin (F3)" })).clicked() {
                    send_cmd_to_host(UiToHostCmd::TriggerPaste);
                }
                let hide_lbl = if self.pin_stats.hidden {
                    if zh { "👁 显示所有贴图" } else { "👁 Show Pins" }
                } else if zh {
                    "🙈 隐藏所有贴图"
                } else {
                    "🙈 Hide Pins"
                };
                if ui.add_sized([130.0, 34.0], egui::Button::new(hide_lbl)).clicked() {
                    send_cmd_to_host(UiToHostCmd::TogglePinsVisibility);
                }
                let ct_lbl = if self.pin_stats.click_through {
                    if zh { "🔓 关闭鼠标穿透" } else { "🔓 Disable Ghost" }
                } else if zh {
                    "👻 开启鼠标穿透"
                } else {
                    "👻 Click-Through"
                };
                if ui.add_sized([130.0, 34.0], egui::Button::new(ct_lbl)).clicked() {
                    send_cmd_to_host(UiToHostCmd::ToggleClickThrough);
                }
                if ui.add_sized([120.0, 34.0], egui::Button::new(if zh { "🗑 销毁所有贴图" } else { "🗑 Destroy Pins" })).clicked() {
                    send_cmd_to_host(UiToHostCmd::DestroyAllPins);
                }
            });
        });

        Self::section_card(ui, if zh { "系统与外观" } else { "System & Appearance" }, |ui| {
            if ui.checkbox(&mut self.config.general.start_with_windows, if zh { "开机自动启动 OpenSnipaste" } else { "Start with Windows" }).changed() {
                self.dirty = true;
            }
            ui.add_space(6.0);

            egui::Grid::new("general_grid").num_columns(2).spacing([20.0, 10.0]).show(ui, |ui| {
                ui.label(if zh { "界面语言" } else { "Language" });
                egui::ComboBox::from_id_salt("lang_cmb")
                    .selected_text(if self.config.is_zh() { "简体中文 (zh-CN)" } else { "English (en-US)" })
                    .show_ui(ui, |ui| {
                        if ui.selectable_value(&mut self.config.general.language, "zh-CN".to_string(), "简体中文 (zh-CN)").changed() {
                            self.dirty = true;
                        }
                        if ui.selectable_value(&mut self.config.general.language, "en-US".to_string(), "English (en-US)").changed() {
                            self.dirty = true;
                        }
                    });
                ui.end_row();

                ui.label(if zh { "主题强调色" } else { "Accent Color" });
                if ui.color_edit_button_srgb(&mut self.config.general.theme_accent).changed() {
                    self.dirty = true;
                }
                ui.end_row();

                ui.label(if zh { "左键点击托盘图标" } else { "Tray Left-Click" });
                let cur_tray = match self.config.general.tray_left_click.as_str() {
                    "paste" => if zh { "贴图 (F3)" } else { "Paste / Pin" },
                    "toggle_pins" => if zh { "隐藏/显示所有贴图" } else { "Toggle Pins" },
                    _ => if zh { "开始截屏 (F1)" } else { "Snip" },
                };
                egui::ComboBox::from_id_salt("tray_click_cmb")
                    .selected_text(cur_tray)
                    .show_ui(ui, |ui| {
                        if ui.selectable_value(&mut self.config.general.tray_left_click, "snip".to_string(), if zh { "开始截屏 (F1)" } else { "Snip" }).changed() {
                            self.dirty = true;
                        }
                        if ui.selectable_value(&mut self.config.general.tray_left_click, "paste".to_string(), if zh { "贴图 (F3)" } else { "Paste / Pin" }).changed() {
                            self.dirty = true;
                        }
                        if ui.selectable_value(&mut self.config.general.tray_left_click, "toggle_pins".to_string(), if zh { "隐藏/显示所有贴图" } else { "Toggle Pins" }).changed() {
                            self.dirty = true;
                        }
                    });
                ui.end_row();

                ui.label(if zh { "最大截图历史回溯数" } else { "Max Snip History" });
                if ui.add(egui::Slider::new(&mut self.config.general.max_snip_history, 1..=100)).changed() {
                    self.dirty = true;
                }
                ui.end_row();
            });

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button(if zh { "📂 打开配置文件目录" } else { "📂 Open Config Folder" }).clicked() {
                    send_cmd_to_host(UiToHostCmd::OpenConfigDir);
                }
                if ui.button(if zh { "📂 打开快速保存目录" } else { "📂 Open Quick Save Folder" }).clicked() {
                    send_cmd_to_host(UiToHostCmd::OpenQuickSaveDir);
                }
            });
        });
    }

    fn ui_conflicts(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let zh = self.zh();
        let conflict_cnt = self.statuses.iter().filter(|s| s.conflict_detected).count();

        ui.horizontal(|ui| {
            ui.heading(if zh { "全局快捷键与冲突检测" } else { "Hotkeys & Conflict Inspector" });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(if zh { "🔄 重新检测冲突" } else { "🔄 Re-scan" }).clicked() {
                    send_cmd_to_host(UiToHostCmd::RescanHotkeys);
                    self.set_toast(if zh { "已重新扫描系统快捷键冲突与运行进程" } else { "Hotkeys re-scanned" });
                }
            });
        });
        ui.add_space(8.0);

        // Override Banner Card
        let banner_bg = if conflict_cnt == 0 {
            Color32::from_rgba_unmultiplied(46, 196, 100, 28)
        } else if self.config.hotkeys.override_other_apps {
            Color32::from_rgba_unmultiplied(32, 160, 255, 32)
        } else {
            Color32::from_rgba_unmultiplied(235, 70, 70, 35)
        };
        let banner_border = if conflict_cnt == 0 {
            Color32::from_rgb(46, 196, 100)
        } else if self.config.hotkeys.override_other_apps {
            Color32::from_rgb(32, 160, 255)
        } else {
            Color32::from_rgb(235, 70, 70)
        };

        egui::Frame::none()
            .fill(banner_bg)
            .stroke(Stroke::new(1.0_f32, banner_border))
            .rounding(Rounding::same(8.0))
            .inner_margin(egui::Margin::same(12.0))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                let summary = if conflict_cnt == 0 {
                    if zh {
                        "✓ 所有快捷键均未与系统其他程序冲突。"
                    } else {
                        "✓ All hotkeys are conflict-free."
                    }
                    .to_string()
                } else if self.config.hotkeys.override_other_apps {
                    if zh {
                        format!("★ 检测到 {} 个快捷键被其他程序占用 —— 独立零阻塞底层键盘钩子已强制覆盖接管！", conflict_cnt)
                    } else {
                        format!("★ {} hotkey conflict(s) detected — overridden cleanly by dedicated low-level hook!", conflict_cnt)
                    }
                } else if zh {
                    format!("⚠ 检测到 {} 个快捷键冲突且未开启覆盖模式，冲突热键将无法响应！", conflict_cnt)
                } else {
                    format!("⚠ {} hotkey conflict(s) blocked! Enable override mode below.", conflict_cnt)
                };
                ui.label(RichText::new(summary).size(14.0).strong());
                ui.add_space(6.0);
                if ui
                    .checkbox(
                        &mut self.config.hotkeys.override_other_apps,
                        if zh {
                            "强制覆盖其他程序快捷键（WH_KEYBOARD_LL 独立线程，<0.1ms 拦截，永不触发超时穿透）"
                        } else {
                            "Override other programs' hotkeys (Dedicated WH_KEYBOARD_LL thread)"
                        },
                    )
                    .changed()
                {
                    send_cmd_to_host(UiToHostCmd::ToggleOverride(
                        self.config.hotkeys.override_other_apps,
                    ));
                }
            });

        ui.add_space(10.0);

        if let Some(banner) = &self.last_probe_banner {
            egui::Frame::none()
                .fill(Color32::from_rgba_unmultiplied(255, 193, 7, 30))
                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(240, 175, 25)))
                .rounding(Rounding::same(6.0))
                .inner_margin(egui::Margin::symmetric(10.0, 6.0))
                .show(ui, |ui| {
                    ui.label(RichText::new(banner).size(13.0));
                });
            ui.add_space(8.0);
        }

        // Editable Hotkey & Conflict Status Table
        Self::section_card(ui, if zh { "快捷键列表与实时冲突状态" } else { "Hotkeys & Conflict Table" }, |ui| {
            let mut probe_req: Option<(i32, String)> = None;
            let mut open_dir_req: Option<String> = None;

            egui::Grid::new("hotkeys_conflict_grid")
                .num_columns(6)
                .striped(true)
                .spacing([12.0, 8.0])
                .show(ui, |ui| {
                    ui.label(RichText::new(if zh { "功能" } else { "Action" }).strong());
                    ui.label(RichText::new(if zh { "快捷键 (可直接编辑)" } else { "Shortcut" }).strong());
                    ui.label(RichText::new(if zh { "状态" } else { "Status" }).strong());
                    ui.label(RichText::new(if zh { "冲突程序 (进程 / PID)" } else { "Conflicting Process" }).strong());
                    ui.label(RichText::new(if zh { "实测定位" } else { "Probe" }).strong());
                    ui.label(RichText::new(if zh { "详情" } else { "Inspect" }).strong());
                    ui.end_row();

                    let statuses_clone = self.statuses.clone();
                    for (idx, st) in statuses_clone.iter().enumerate() {
                        let lbl = if zh { st.label_zh } else { st.label_en };
                        let selected = self.selected_hotkey_idx == idx;
                        if ui.selectable_label(selected, lbl).clicked() {
                            self.selected_hotkey_idx = idx;
                        }

                        // Inline editable shortcut bound directly to AppConfig
                        let field = match st.id {
                            crate::hotkeys::HK_SNIP => Some(&mut self.config.hotkeys.snip),
                            crate::hotkeys::HK_PASTE => Some(&mut self.config.hotkeys.paste),
                            crate::hotkeys::HK_HIDE_SHOW_PINS => Some(&mut self.config.hotkeys.hide_show_pins),
                            crate::hotkeys::HK_SNIP_AND_COPY => Some(&mut self.config.hotkeys.snip_and_copy),
                            crate::hotkeys::HK_DELAYED_SNIP => Some(&mut self.config.hotkeys.delayed_snip),
                            crate::hotkeys::HK_TOGGLE_CLICK_THROUGH => Some(&mut self.config.hotkeys.toggle_click_through),
                            crate::hotkeys::HK_REPEAT_LAST_SNIP => Some(&mut self.config.hotkeys.repeat_last_snip),
                            _ => None,
                        };
                        if let Some(f) = field {
                            if ui.add_sized([125.0, 24.0], egui::TextEdit::singleline(f)).changed() {
                                self.dirty = true;
                            }
                        } else {
                            ui.label(&st.spec);
                        }

                        // Colored Status Pill
                        let (pill_txt, pill_col) = if !st.valid {
                            (if zh { "未设置" } else { "Unset" }, Color32::GRAY)
                        } else if !st.conflict_detected {
                            (if zh { "✓ 正常" } else { "✓ OK" }, Color32::from_rgb(40, 175, 95))
                        } else if st.override_active {
                            (if zh { "★ 已强制覆盖" } else { "★ Overridden" }, Color32::from_rgb(32, 145, 245))
                        } else {
                            (if zh { "⚠ 冲突失效" } else { "⚠ Blocked" }, Color32::from_rgb(225, 65, 65))
                        };
                        egui::Frame::none()
                            .fill(pill_col)
                            .rounding(Rounding::same(5.0))
                            .inner_margin(egui::Margin::symmetric(7.0, 2.0))
                            .show(ui, |ui| {
                                ui.label(RichText::new(pill_txt).size(11.5).strong().color(Color32::WHITE));
                            });

                        // Conflicting process summary
                        if !st.conflict_detected {
                            ui.label(RichText::new("-").weak());
                        } else if let Some(first) = st.conflicts.first() {
                            let tag = match first.confidence {
                                ConflictConfidence::ConfirmedLive => "[已实测]",
                                ConflictConfidence::ConfirmedConfig => "[配置确认]",
                                ConflictConfidence::SuspectedRunning => "[疑似]",
                            };
                            let text = format!("{} {} ({})", tag, first.process_name, first.pid);
                            let resp = ui.label(RichText::new(text).color(Color32::from_rgb(255, 190, 75)));
                            if !first.exe_path.is_empty() {
                                resp.on_hover_text(&first.exe_path);
                            }
                        } else {
                            ui.label(RichText::new(if zh { "未知进程(点右侧实测)" } else { "Unknown (Probe)" }).color(Color32::from_rgb(255, 165, 70)));
                        }

                        // Live Probe button
                        let busy = self.probing_hotkey_id.is_some();
                        if ui
                            .add_enabled(
                                !busy && st.valid,
                                egui::Button::new(if zh { "🎯 实测" } else { "🎯 Probe" }),
                            )
                            .clicked()
                        {
                            self.selected_hotkey_idx = idx;
                            probe_req = Some((st.id, st.spec.clone()));
                        }

                        // Open exe folder button
                        let path_opt = st
                            .conflicts
                            .iter()
                            .find(|c| !c.exe_path.is_empty())
                            .map(|c| c.exe_path.clone());
                        if ui
                            .add_enabled(
                                path_opt.is_some(),
                                egui::Button::new(if zh { "📂 目录" } else { "📂 Folder" }),
                            )
                            .clicked()
                        {
                            open_dir_req = path_opt;
                        }
                        ui.end_row();
                    }
                });

            if let Some((id, spec)) = probe_req {
                self.trigger_live_probe(id, spec, ctx.clone());
            }
            if let Some(p) = open_dir_req {
                open_exe_in_explorer(&p);
            }
        });

        // Detailed Inspector Card for Selected Row
        if let Some(st) = self.statuses.get(self.selected_hotkey_idx) {
            Self::section_card(
                ui,
                &format!(
                    "{}: {} ({})",
                    if zh { "选中热键详情" } else { "Selected Hotkey Details" },
                    if zh { st.label_zh } else { st.label_en },
                    st.spec
                ),
                |ui| {
                    if !st.conflict_detected {
                        ui.label(if zh {
                            "该快捷键在系统中空闲，未检测到其他程序注册占用。"
                        } else {
                            "This hotkey is free and not registered by any other application."
                        });
                    } else if st.conflicts.is_empty() {
                        ui.label(if zh {
                            "检测到该快捷键已被系统内某个程序占用，但未匹配到常见热键进程列表。点击上方该行的「🎯 实测」按钮可自动放行一次并精准抓出占用进程名与路径。"
                        } else {
                            "Conflict detected, no known preset process matched. Click '🎯 Probe' to identify the exact owner."
                        });
                    } else {
                        for (i, c) in st.conflicts.iter().enumerate() {
                            let tag = match c.confidence {
                                ConflictConfidence::ConfirmedLive => "【已实测确认】",
                                ConflictConfidence::ConfirmedConfig => "【配置文件确认】",
                                ConflictConfidence::SuspectedRunning => "【疑似占用进程】",
                            };
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(format!("{}. {} {} (PID: {})", i + 1, tag, c.process_name, c.pid)).strong());
                                if !c.exe_path.is_empty() && ui.small_button(if zh { "在资源管理器中定位" } else { "Reveal in Explorer" }).clicked() {
                                    open_exe_in_explorer(&c.exe_path);
                                }
                            });
                            if !c.exe_path.is_empty() {
                                ui.label(RichText::new(format!("   路径: {}", c.exe_path)).size(12.0).weak());
                            }
                            if !c.window_title.is_empty() {
                                ui.label(RichText::new(format!("   窗口: {}", c.window_title)).size(12.0).weak());
                            }
                            ui.label(RichText::new(format!("   说明: {}", c.reason)).size(12.0));
                            ui.add_space(4.0);
                        }
                    }
                },
            );
        }
    }

    fn ui_history(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let zh = self.zh();
        if !self.history_loaded {
            self.reload_history(ctx);
        }

        ui.horizontal(|ui| {
            ui.heading(if zh {
                format!(
                    "截图历史记录（保留最近 {} 张，当前 {} 张）",
                    self.config.general.max_snip_history,
                    self.history_items.len()
                )
            } else {
                format!(
                    "Screenshot History ({} / {})",
                    self.history_items.len(),
                    self.config.general.max_snip_history
                )
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(
                        !self.history_items.is_empty(),
                        egui::Button::new(if zh { "🗑 清空全部" } else { "🗑 Clear All" }),
                    )
                    .clicked()
                {
                    send_cmd_to_host(UiToHostCmd::ClearAllHistory);
                    self.history_items.clear();
                    self.history_textures.clear();
                    self.set_toast(if zh { "已清空全部截图历史" } else { "History cleared" });
                }
                if ui
                    .button(if zh { "📂 打开历史目录" } else { "📂 Open Folder" })
                    .clicked()
                {
                    send_cmd_to_host(UiToHostCmd::OpenHistoryDir);
                }
                if ui.button(if zh { "🔄 刷新" } else { "🔄 Refresh" }).clicked() {
                    self.reload_history(ctx);
                }
            });
        });

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(if zh { "保留历史截图上限:" } else { "Max Kept Screenshots:" });
            if ui
                .add(egui::Slider::new(
                    &mut self.config.general.max_snip_history,
                    5..=50,
                ))
                .changed()
            {
                self.dirty = true;
            }
            ui.label(RichText::new(if zh { "（默认 20 张，超出自动清理最旧截图，重启软件不丢失）" } else { "(Default 20, persisted across restarts)" }).size(12.0).weak());
        });
        ui.add_space(8.0);

        if self.history_items.is_empty() {
            Self::section_card(ui, if zh { "暂无截图历史" } else { "No Screenshots Yet" }, |ui| {
                ui.label(if zh {
                    "按 F1 截屏后（复制、贴图、保存或图片转文字），会自动在此保留最近 20 张截图，方便随时回溯、重新贴图或识别文字。"
                } else {
                    "Completed screenshots (copy, pin, save, OCR) will automatically appear here."
                });
            });
            return;
        }

        let items_snapshot = self.history_items.clone();
        let mut deleted_id: Option<u64> = None;

        for (idx, it) in items_snapshot.iter().enumerate() {
            let rec = &it.record;
            egui::Frame::group(ui.style())
                .rounding(Rounding::same(8.0))
                .inner_margin(egui::Margin::same(10.0))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        // Thumbnail preview box
                        if let Some(tex) = self.history_textures.get(&rec.id) {
                            let max_w = 180.0_f32;
                            let max_h = 104.0_f32;
                            let scale = (max_w / it.thumb_w.max(1) as f32)
                                .min(max_h / it.thumb_h.max(1) as f32)
                                .min(1.0);
                            let sz = Vec2::new(
                                (it.thumb_w as f32 * scale).max(32.0),
                                (it.thumb_h as f32 * scale).max(24.0),
                            );
                            egui::Frame::none()
                                .fill(Color32::from_gray(28))
                                .stroke(Stroke::new(1.0_f32, Color32::from_gray(70)))
                                .rounding(Rounding::same(4.0))
                                .inner_margin(egui::Margin::same(3.0))
                                .show(ui, |ui| {
                                    ui.image((tex.id(), sz));
                                });
                        }
                        ui.add_space(10.0);

                        // Metadata & actions
                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!("#{}  {}", idx + 1, rec.timestamp))
                                        .size(14.0)
                                        .strong(),
                                );
                                egui::Frame::none()
                                    .fill(Color32::from_rgb(32, 145, 240))
                                    .rounding(Rounding::same(4.0))
                                    .inner_margin(egui::Margin::symmetric(6.0, 1.0))
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new(&rec.action)
                                                .size(11.0)
                                                .color(Color32::WHITE),
                                        );
                                    });
                            });
                            ui.label(
                                RichText::new(format!(
                                    "尺寸: {} × {} px   |   文件: {}",
                                    rec.width, rec.height, rec.file_name
                                ))
                                .size(12.0)
                                .weak(),
                            );
                            ui.add_space(10.0);
                            ui.horizontal_wrapped(|ui| {
                                if ui.button(if zh { "📋 复制" } else { "📋 Copy" }).clicked() {
                                    send_cmd_to_host(UiToHostCmd::CopyHistoryItem(rec.id));
                                    self.set_toast("✓ 已将历史截图复制到剪贴板");
                                }
                                if ui.button(if zh { "📌 贴到屏幕" } else { "📌 Pin" }).clicked() {
                                    send_cmd_to_host(UiToHostCmd::PinHistoryItem(rec.id));
                                    self.set_toast("✓ 已将历史截图贴到屏幕");
                                }
                                if ui.button(if zh { "📝 图片转文字" } else { "📝 OCR" }).clicked() {
                                    send_cmd_to_host(UiToHostCmd::OcrHistoryItem(rec.id));
                                }
                                if ui.button(if zh { "💾 另存为" } else { "💾 Save As" }).clicked() {
                                    send_cmd_to_host(UiToHostCmd::SaveHistoryItem(rec.id));
                                }
                                if ui.button(if zh { "🗑 删除" } else { "🗑 Delete" }).clicked() {
                                    deleted_id = Some(rec.id);
                                }
                            });
                        });
                    });
                });
            ui.add_space(6.0);
        }

        if let Some(id) = deleted_id {
            send_cmd_to_host(UiToHostCmd::DeleteHistoryItem(id));
            self.history_items.retain(|it| it.record.id != id);
            self.history_textures.remove(&id);
            self.set_toast("✓ 已删除该条历史截图");
        }
    }

    fn ui_ocr_popup(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let zh = self.zh();

        // Compact Popup Header
        ui.horizontal(|ui| {
            ui.heading(if zh { "📝 图片转文字" } else { "📝 Image to Text (OCR)" });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(if zh { "✕ 关闭 (Esc)" } else { "✕ Close" }).clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                }
                if let Some(img) = self.ocr_source_image.clone() {
                    if ui
                        .add_enabled(
                            !self.ocr_busy,
                            egui::Button::new(if zh { "🔄 重新识别" } else { "🔄 Re-run" }),
                        )
                        .clicked()
                    {
                        self.ocr_error = None;
                        self.ocr_busy = true;
                        spawn_ocr_worker(img, self.config.ocr.clone());
                    }
                }
                // Built-in offline language selector (only shown if multiple installed)
                if self.ocr_languages.len() > 1 {
                    let cur_lbl = if self.config.ocr.language_tag == "auto" {
                        if zh { "语言: 自动" } else { "Lang: Auto" }.to_string()
                    } else {
                        self.ocr_languages
                            .iter()
                            .find(|(t, _)| t == &self.config.ocr.language_tag)
                            .map(|(_, n)| n.clone())
                            .unwrap_or_else(|| self.config.ocr.language_tag.clone())
                    };
                    egui::ComboBox::from_id_salt("ocr_lang_quick")
                        .selected_text(cur_lbl)
                        .width(130.0)
                        .show_ui(ui, |ui| {
                            let mut changed = ui
                                .selectable_value(
                                    &mut self.config.ocr.language_tag,
                                    "auto".to_string(),
                                    if zh { "自动 (推荐)" } else { "Auto" },
                                )
                                .changed();
                            for (tag, name) in &self.ocr_languages {
                                if ui
                                    .selectable_value(
                                        &mut self.config.ocr.language_tag,
                                        tag.clone(),
                                        name,
                                    )
                                    .changed()
                                {
                                    changed = true;
                                }
                            }
                            if changed {
                                send_cmd_to_host(UiToHostCmd::ApplyConfig(self.config.clone()));
                                if let Some(img) = self.ocr_source_image.clone() {
                                    self.ocr_busy = true;
                                    spawn_ocr_worker(img, self.config.ocr.clone());
                                }
                            }
                        });
                }
            });
        });
        ui.add_space(6.0);

        // Loading indicator
        if self.ocr_busy {
            ctx.request_repaint_after(std::time::Duration::from_millis(60));
            egui::Frame::none()
                .fill(Color32::from_rgba_unmultiplied(32, 160, 255, 28))
                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(32, 160, 255)))
                .rounding(Rounding::same(8.0))
                .inner_margin(egui::Margin::same(18.0))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new("正在使用内置轻量离线 OCR 识别图片文字...")
                                .size(14.0)
                                .strong(),
                        );
                    });
                });
            return;
        }

        // Error banner
        if let Some(err) = &self.ocr_error {
            egui::Frame::none()
                .fill(Color32::from_rgba_unmultiplied(230, 65, 65, 32))
                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(230, 65, 65)))
                .rounding(Rounding::same(8.0))
                .inner_margin(egui::Margin::same(12.0))
                .show(ui, |ui| {
                    ui.label(RichText::new(format!("⚠ 识别失败: {}", err)).strong());
                });
            ui.add_space(8.0);
        }

        // Recognition status summary
        if let Some(res) = &self.ocr_result {
            egui::Frame::none()
                .fill(Color32::from_rgba_unmultiplied(46, 196, 100, 24))
                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(46, 196, 100)))
                .rounding(Rounding::same(6.0))
                .inner_margin(egui::Margin::symmetric(12.0, 6.0))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    let out_lines = self
                        .ocr_output_text
                        .lines()
                        .filter(|l| !l.trim().is_empty())
                        .count();
                    ui.label(
                        RichText::new(format!(
                            "✓ {}  |  耗时 {} ms  |  有效 {} 行（原始 {} 行） |  共 {} 字符",
                            res.engine_label,
                            res.elapsed_ms,
                            out_lines,
                            self.ocr_lines.len(),
                            self.ocr_output_text.chars().count()
                        ))
                        .size(12.5)
                        .strong(),
                    );
                });
            ui.add_space(8.0);
        }

        // ---------------- Rich Layout & Anti-Gibberish Filter Bar ----------------
        let mut layout_changed = false;
        Self::section_card(
            ui,
            if zh { "识别过滤与排版组合" } else { "Confidence Filter & Layout" },
            |ui| {
                // Row 1: Anti-gibberish confidence filter
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("防乱码过滤:").strong());
                    let filters: &[(OcrFilterLevel, &str, &str)] = &[
                        (
                            OcrFilterLevel::Strict,
                            "严格 (默认·仅高把握正文)",
                            "大幅剔除图标/边框/低置信度杂符与孤立噪点",
                        ),
                        (
                            OcrFilterLevel::Standard,
                            "标准",
                            "过滤常见图标误识别、纯符号行与乱码字符，保留正常中英文与标点",
                        ),
                        (
                            OcrFilterLevel::Relaxed,
                            "宽松 (全部原始输出)",
                            "不做置信度过滤，完整显示引擎识别的全部字符",
                        ),
                    ];
                    for &(lvl, lbl, tip) in filters {
                        if ui
                            .selectable_label(self.ocr_layout.filter == lvl, lbl)
                            .on_hover_text(tip)
                            .clicked()
                        {
                            self.ocr_layout.filter = lvl;
                            layout_changed = true;
                        }
                    }
                });

                ui.add_space(5.0);
                // Row 2: Layout Modes
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("排版模式:").strong());
                    let modes: &[(OcrLayoutMode, &str)] = &[
                        (OcrLayoutMode::Original, "原始换行"),
                        (OcrLayoutMode::SmartParagraph, "智能分段"),
                        (OcrLayoutMode::SingleLineTight, "合并单行(紧凑)"),
                        (OcrLayoutMode::SingleLineSpace, "合并单行(空格)"),
                        (OcrLayoutMode::CustomSeparator, "自定义分隔符"),
                        (OcrLayoutMode::MarkdownBullet, "MD 列表 (-)"),
                        (OcrLayoutMode::MarkdownNumbered, "编号列表 (1.)"),
                        (OcrLayoutMode::TableTsv, "Excel 表格 (TSV)"),
                        (OcrLayoutMode::JsonArray, "JSON 数组"),
                    ];
                    for &(m, lbl) in modes {
                        if ui.selectable_label(self.ocr_layout.mode == m, lbl).clicked() {
                            self.ocr_layout.mode = m;
                            layout_changed = true;
                        }
                    }
                });

                if self.ocr_layout.mode == OcrLayoutMode::CustomSeparator {
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label("分隔符:");
                        if ui
                            .add_sized(
                                [110.0, 22.0],
                                egui::TextEdit::singleline(&mut self.ocr_layout.custom_separator),
                            )
                            .changed()
                        {
                            layout_changed = true;
                        }
                        for &(lbl, val) in &[
                            ("英文逗号 ,", ", "),
                            ("中文逗号 ，", "，"),
                            ("分号 ;", "; "),
                            ("竖线 |", " | "),
                            ("制表符 \\t", "\\t"),
                            ("空行分段", "\\n\\n"),
                        ] {
                            if ui.small_button(lbl).clicked() {
                                self.ocr_layout.custom_separator = val.to_string();
                                layout_changed = true;
                            }
                        }
                    });
                }

                ui.add_space(5.0);
                // Row 3: Cleanup toggles + keyword filter
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("清洗组合:").strong());
                    if ui.checkbox(&mut self.ocr_layout.trim_lines, "去首尾空格").changed() {
                        layout_changed = true;
                    }
                    if ui.checkbox(&mut self.ocr_layout.skip_empty, "过滤空行").changed() {
                        layout_changed = true;
                    }
                    if ui.checkbox(&mut self.ocr_layout.remove_cjk_spaces, "去除中文间空格").changed() {
                        layout_changed = true;
                    }
                    if ui.checkbox(&mut self.ocr_layout.deduplicate, "去除重复行").changed() {
                        layout_changed = true;
                    }
                    if ui.checkbox(&mut self.ocr_layout.normalize_punctuation, "转半角标点").changed() {
                        layout_changed = true;
                    }
                    if ui.checkbox(&mut self.ocr_layout.add_line_numbers, "加行号").changed() {
                        layout_changed = true;
                    }
                    ui.add_space(8.0);
                    ui.label("筛选:");
                    if ui
                        .add_sized(
                            [130.0, 22.0],
                            egui::TextEdit::singleline(&mut self.ocr_layout.filter_keyword)
                                .hint_text("按关键词过滤行..."),
                        )
                        .changed()
                    {
                        layout_changed = true;
                    }
                });
            },
        );

        // ---------------- Two-Column Workspace: Left Original Image | Right OCR Text ----------------
        ui.columns(2, |cols| {
            // Left: Original Screenshot Preview
            cols[0].group(|ui| {
                ui.set_min_height(310.0);
                ui.horizontal(|ui| {
                    let dim_str = self
                        .ocr_source_image
                        .as_ref()
                        .map(|i| format!("原始图片 ({} × {})", i.width, i.height))
                        .unwrap_or_else(|| "原始图片".to_string());
                    ui.label(RichText::new(dim_str).strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("+").clicked() {
                            let base = if self.ocr_image_zoom <= 0.0 { 1.0 } else { self.ocr_image_zoom };
                            self.ocr_image_zoom = (base * 1.25).min(4.0);
                        }
                        if ui.small_button("-").clicked() {
                            let base = if self.ocr_image_zoom <= 0.0 { 1.0 } else { self.ocr_image_zoom };
                            self.ocr_image_zoom = (base / 1.25).max(0.25);
                        }
                        if ui
                            .selectable_label((self.ocr_image_zoom - 1.0).abs() < 0.01, "100%")
                            .clicked()
                        {
                            self.ocr_image_zoom = 1.0;
                        }
                        if ui
                            .selectable_label(self.ocr_image_zoom <= 0.0, "自适应")
                            .clicked()
                        {
                            self.ocr_image_zoom = 0.0;
                        }
                    });
                });
                ui.separator();

                let avail = ui.available_size();
                let view_h = avail.y.max(280.0);
                egui::ScrollArea::both()
                    .id_salt("ocr_img_preview_scroll")
                    .max_height(view_h)
                    .show(ui, |ui| {
                        if let (Some(tex), Some(img)) =
                            (&self.ocr_image_texture, &self.ocr_source_image)
                        {
                            let iw = img.width.max(1) as f32;
                            let ih = img.height.max(1) as f32;
                            let draw_sz = if self.ocr_image_zoom <= 0.0 {
                                let max_w = (avail.x - 14.0).max(120.0);
                                let max_h = (view_h - 14.0).max(120.0);
                                let scale = (max_w / iw).min(max_h / ih).min(1.0);
                                Vec2::new(iw * scale, ih * scale)
                            } else {
                                Vec2::new(iw * self.ocr_image_zoom, ih * self.ocr_image_zoom)
                            };
                            ui.image((tex.id(), draw_sz));
                        } else {
                            ui.label(RichText::new("暂无图片预览").weak());
                        }
                    });
            });

            // Right: Live Editable OCR Text & Actions
            cols[1].group(|ui| {
                ui.set_min_height(310.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("识别文字结果（支持直接编辑）").strong());
                    if self.ocr_manual_edited {
                        ui.label(RichText::new("· 已手动修改").size(11.5).weak());
                    }
                });
                ui.separator();
                egui::ScrollArea::vertical()
                    .id_salt("ocr_output_scroll")
                    .max_height(265.0)
                    .show(ui, |ui| {
                        let resp = ui.add_sized(
                            [ui.available_width(), 255.0],
                            egui::TextEdit::multiline(&mut self.ocr_output_text)
                                .desired_width(f32::INFINITY),
                        );
                        if resp.changed() {
                            self.ocr_manual_edited = true;
                        }
                    });
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    let ac = self.config.general.theme_accent;
                    let copy_btn = egui::Button::new(
                        RichText::new("📋 复制文字").color(Color32::WHITE).strong(),
                    )
                    .fill(Color32::from_rgb(ac[0], ac[1], ac[2]));
                    if ui.add_sized([105.0, 30.0], copy_btn).clicked() {
                        let _ = copy_text_to_clipboard(&self.ocr_output_text);
                        self.set_toast("✓ 已将文字复制到剪贴板！");
                    }
                    if ui.add_sized([125.0, 30.0], egui::Button::new("📌 转为文字贴图")).clicked() {
                        if !self.ocr_output_text.trim().is_empty() {
                            send_cmd_to_host(UiToHostCmd::PinTextCard(
                                self.ocr_output_text.clone(),
                            ));
                            self.set_toast("✓ 已生成悬浮文字贴图！");
                        }
                    }
                    if ui.add_sized([100.0, 30.0], egui::Button::new("💾 导出文本")).clicked() {
                        let out_dir = Path::new(&self.config.output.quick_save_dir);
                        let _ = std::fs::create_dir_all(out_dir);
                        let fname = format!(
                            "OCR_{}.txt",
                            chrono::Local::now().format("%Y-%m-%d_%H-%M-%S")
                        );
                        let path = out_dir.join(fname);
                        if std::fs::write(&path, &self.ocr_output_text).is_ok() {
                            self.set_toast(format!("✓ 已导出至 {}", path.display()));
                        }
                    }
                });
            });
        });

        if layout_changed {
            self.rebuild_ocr_output();
        }
    }

    fn ui_snip(&mut self, ui: &mut egui::Ui) {
        let zh = self.zh();
        ui.heading(if zh { "截屏设置" } else { "Snip Settings" });
        ui.add_space(10.0);

        Self::section_card(ui, if zh { "检测与捕获" } else { "Detection & Capture" }, |ui| {
            if ui.checkbox(&mut self.config.snip.auto_detect_windows, if zh { "自动检测窗口边界 (DWM 真实无阴影框)" } else { "Auto-detect window bounds (DWM)" }).changed() {
                self.dirty = true;
            }
            if ui.checkbox(&mut self.config.snip.auto_detect_ui_elements, if zh { "自动检测界面控件层级 (UI Automation，滚轮/Tab 切换)" } else { "Auto-detect UI elements (UI Automation)" }).changed() {
                self.dirty = true;
            }
            if ui.checkbox(&mut self.config.snip.capture_cursor, if zh { "截屏包含鼠标指针" } else { "Include mouse cursor" }).changed() {
                self.dirty = true;
            }
            if ui.checkbox(&mut self.config.snip.show_magnifier, if zh { "显示 9× 实时放大镜与取色器" } else { "Show 9× magnifier & color picker" }).changed() {
                self.dirty = true;
            }
            if ui.checkbox(&mut self.config.snip.show_size_info, if zh { "选区左上角显示尺寸信息徽章" } else { "Show selection size badge" }).changed() {
                self.dirty = true;
            }
        });

        Self::section_card(ui, if zh { "视觉与交互" } else { "Visuals & Interaction" }, |ui| {
            egui::Grid::new("snip_grid").num_columns(2).spacing([20.0, 10.0]).show(ui, |ui| {
                ui.label(if zh { "遮罩暗度 (0-255)" } else { "Mask Opacity" });
                if ui.add(egui::Slider::new(&mut self.config.snip.mask_opacity, 0..=230)).changed() {
                    self.dirty = true;
                }
                ui.end_row();

                ui.label(if zh { "选区边框颜色" } else { "Selection Border Color" });
                if ui.color_edit_button_srgb(&mut self.config.snip.border_color).changed() {
                    self.dirty = true;
                }
                ui.end_row();

                ui.label(if zh { "选区边框宽度 (px)" } else { "Border Width" });
                if ui.add(egui::Slider::new(&mut self.config.snip.border_width, 1.0..=6.0)).changed() {
                    self.dirty = true;
                }
                ui.end_row();

                ui.label(if zh { "延时截屏秒数" } else { "Delayed Snip (sec)" });
                if ui.add(egui::Slider::new(&mut self.config.snip.delayed_snip_seconds, 1..=15)).changed() {
                    self.dirty = true;
                }
                ui.end_row();

                ui.label(if zh { "默认取色格式" } else { "Default Color Format" });
                egui::ComboBox::from_id_salt("color_fmt_cmb")
                    .selected_text(&self.config.snip.color_format)
                    .show_ui(ui, |ui| {
                        for fmt in ["HEX", "RGB", "HSL"] {
                            if ui.selectable_value(&mut self.config.snip.color_format, fmt.to_string(), fmt).changed() {
                                self.dirty = true;
                            }
                        }
                    });
                ui.end_row();

                ui.label(if zh { "双击选区动作" } else { "Double-Click Selection" });
                let cur_dbl = match self.config.snip.double_click_action.as_str() {
                    "pin" => if zh { "贴到屏幕" } else { "Pin to Screen" },
                    "save" => if zh { "快速保存" } else { "Quick Save" },
                    _ => if zh { "复制到剪贴板" } else { "Copy to Clipboard" },
                };
                egui::ComboBox::from_id_salt("snip_dbl_cmb")
                    .selected_text(cur_dbl)
                    .show_ui(ui, |ui| {
                        if ui.selectable_value(&mut self.config.snip.double_click_action, "copy".to_string(), if zh { "复制到剪贴板" } else { "Copy" }).changed() {
                            self.dirty = true;
                        }
                        if ui.selectable_value(&mut self.config.snip.double_click_action, "pin".to_string(), if zh { "贴到屏幕" } else { "Pin" }).changed() {
                            self.dirty = true;
                        }
                        if ui.selectable_value(&mut self.config.snip.double_click_action, "save".to_string(), if zh { "快速保存" } else { "Quick Save" }).changed() {
                            self.dirty = true;
                        }
                    });
                ui.end_row();
            });
        });
    }

    fn ui_output(&mut self, ui: &mut egui::Ui) {
        let zh = self.zh();
        ui.heading(if zh { "输出与快速保存" } else { "Output & Quick Save" });
        ui.add_space(10.0);

        Self::section_card(ui, if zh { "快速保存配置" } else { "Quick Save" }, |ui| {
            egui::Grid::new("output_grid").num_columns(2).spacing([20.0, 10.0]).show(ui, |ui| {
                ui.label(if zh { "保存目录" } else { "Save Folder" });
                ui.horizontal(|ui| {
                    if ui.add_sized([360.0, 24.0], egui::TextEdit::singleline(&mut self.config.output.quick_save_dir)).changed() {
                        self.dirty = true;
                    }
                    if ui.button(if zh { "📂 打开" } else { "📂 Open" }).clicked() {
                        send_cmd_to_host(UiToHostCmd::OpenQuickSaveDir);
                    }
                });
                ui.end_row();

                ui.label(if zh { "文件名模板" } else { "Filename Pattern" });
                if ui.add_sized([360.0, 24.0], egui::TextEdit::singleline(&mut self.config.output.quick_save_pattern)).changed() {
                    self.dirty = true;
                }
                ui.end_row();

                ui.label(if zh { "实时预览" } else { "Live Preview" });
                let preview = format!(
                    "{}.{}",
                    chrono::Local::now().format(&self.config.output.quick_save_pattern),
                    self.config.output.default_format
                );
                ui.label(RichText::new(preview).monospace().color(Color32::from_rgb(72, 190, 255)));
                ui.end_row();

                ui.label(if zh { "默认图片格式" } else { "Default Format" });
                egui::ComboBox::from_id_salt("out_fmt_cmb")
                    .selected_text(self.config.output.default_format.to_uppercase())
                    .show_ui(ui, |ui| {
                        for fmt in ["png", "jpg", "webp", "bmp"] {
                            if ui.selectable_value(&mut self.config.output.default_format, fmt.to_string(), fmt.to_uppercase()).changed() {
                                self.dirty = true;
                            }
                        }
                    });
                ui.end_row();

                ui.label(if zh { "JPEG 压缩质量" } else { "JPEG Quality" });
                if ui.add(egui::Slider::new(&mut self.config.output.jpeg_quality, 50..=100)).changed() {
                    self.dirty = true;
                }
                ui.end_row();
            });

            ui.add_space(8.0);
            if ui.checkbox(&mut self.config.output.auto_copy_on_save, if zh { "保存图片时同时复制到剪贴板" } else { "Auto-copy to clipboard on save" }).changed() {
                self.dirty = true;
            }
            if ui.checkbox(&mut self.config.output.auto_save_on_copy, if zh { "复制到剪贴板时自动快速保存一份" } else { "Auto-save copy to Quick Save folder" }).changed() {
                self.dirty = true;
            }
        });
    }

    fn ui_paste(&mut self, ui: &mut egui::Ui) {
        let zh = self.zh();
        ui.heading(if zh { "贴图行为与分组管理" } else { "Paste / Pin & Groups" });
        ui.add_space(10.0);

        Self::section_card(ui, if zh { "悬浮贴图设置" } else { "Floating Pin Behavior" }, |ui| {
            if ui.checkbox(&mut self.config.paste.show_shadow, if zh { "贴图窗口显示柔和 Alpha 投影" } else { "Show soft alpha drop shadow" }).changed() {
                self.dirty = true;
            }
            if ui.checkbox(&mut self.config.paste.smooth_scaling, if zh { "平滑缩放（放大超 200% 自动切换清晰像素网格）" } else { "Smooth scaling (>200% crisp nearest-neighbor)" }).changed() {
                self.dirty = true;
            }
            if ui.checkbox(&mut self.config.paste.snap_to_edges, if zh { "拖动贴图自动吸附屏幕边缘" } else { "Snap pins to screen edges" }).changed() {
                self.dirty = true;
            }
            ui.add_space(6.0);

            egui::Grid::new("paste_grid").num_columns(2).spacing([20.0, 10.0]).show(ui, |ui| {
                ui.label(if zh { "默认不透明度" } else { "Default Opacity" });
                let mut pct = (self.config.paste.default_opacity * 100.0).round() as u32;
                if ui.add(egui::Slider::new(&mut pct, 10..=100).suffix("%")).changed() {
                    self.config.paste.default_opacity = (pct as f32) / 100.0;
                    self.dirty = true;
                }
                ui.end_row();

                ui.label(if zh { "缩略图尺寸 (px)" } else { "Thumbnail Size" });
                if ui.add(egui::Slider::new(&mut self.config.paste.thumbnail_size, 48..=260)).changed() {
                    self.dirty = true;
                }
                ui.end_row();

                ui.label(if zh { "双击贴图动作" } else { "Double-Click Pin" });
                let cur_dbl = match self.config.paste.double_click_action.as_str() {
                    "thumbnail" => if zh { "切换缩略图模式" } else { "Toggle Thumbnail" },
                    "copy" => if zh { "复制图像" } else { "Copy Image" },
                    "none" => if zh { "无操作" } else { "None" },
                    _ => if zh { "关闭贴图" } else { "Close Pin" },
                };
                egui::ComboBox::from_id_salt("pin_dbl_cmb")
                    .selected_text(cur_dbl)
                    .show_ui(ui, |ui| {
                        if ui.selectable_value(&mut self.config.paste.double_click_action, "close".to_string(), if zh { "关闭贴图" } else { "Close Pin" }).changed() {
                            self.dirty = true;
                        }
                        if ui.selectable_value(&mut self.config.paste.double_click_action, "thumbnail".to_string(), if zh { "切换缩略图模式" } else { "Toggle Thumbnail" }).changed() {
                            self.dirty = true;
                        }
                        if ui.selectable_value(&mut self.config.paste.double_click_action, "copy".to_string(), if zh { "复制图像" } else { "Copy Image" }).changed() {
                            self.dirty = true;
                        }
                        if ui.selectable_value(&mut self.config.paste.double_click_action, "none".to_string(), if zh { "无操作" } else { "None" }).changed() {
                            self.dirty = true;
                        }
                    });
                ui.end_row();
            });
        });

        Self::section_card(ui, if zh { "剪贴板纯文本转贴图样式" } else { "Text-to-Pin Card Style" }, |ui| {
            ui.horizontal(|ui| {
                ui.label(if zh { "字号" } else { "Font Size" });
                if ui.add(egui::Slider::new(&mut self.config.paste.text_font_size, 12.0..=36.0)).changed() {
                    self.dirty = true;
                }
                ui.add_space(14.0);
                ui.label(if zh { "文字颜色" } else { "Text" });
                if ui.color_edit_button_srgb(&mut self.config.paste.text_fg_color).changed() {
                    self.dirty = true;
                }
                ui.add_space(10.0);
                ui.label(if zh { "卡片背景" } else { "Background" });
                if ui.color_edit_button_srgb(&mut self.config.paste.text_bg_color).changed() {
                    self.dirty = true;
                }
            });
            ui.add_space(8.0);
            let fg = self.config.paste.text_fg_color;
            let bg = self.config.paste.text_bg_color;
            egui::Frame::none()
                .fill(Color32::from_rgb(bg[0], bg[1], bg[2]))
                .stroke(Stroke::new(1.0_f32, Color32::from_gray(170)))
                .rounding(Rounding::same(6.0))
                .inner_margin(egui::Margin::symmetric(14.0, 10.0))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(if zh {
                            "示例便签预览：按 F3 可将剪贴板纯文本自动贴成精美悬浮便签！"
                        } else {
                            "Preview Card: Press F3 to pin clipboard text as a crisp floating note!"
                        })
                        .size(self.config.paste.text_font_size.clamp(12.0, 24.0))
                        .color(Color32::from_rgb(fg[0], fg[1], fg[2])),
                    );
                });
        });

        Self::section_card(ui, if zh { "贴图分组管理" } else { "Pin Groups" }, |ui| {
            ui.horizontal_wrapped(|ui| {
                let groups_clone = self.config.paste.groups.clone();
                let mut delete_idx: Option<usize> = None;
                for (i, grp) in groups_clone.iter().enumerate() {
                    let is_active = &self.config.paste.active_group == grp;
                    ui.horizontal(|ui| {
                        if ui.selectable_label(is_active, RichText::new(format!("📁 {}", grp)).size(13.5)).clicked() {
                            self.config.paste.active_group = grp.clone();
                            send_cmd_to_host(UiToHostCmd::SwitchPinGroup(grp.clone()));
                            self.dirty = true;
                        }
                        if groups_clone.len() > 1 && !is_active && ui.small_button("×").clicked() {
                            delete_idx = Some(i);
                        }
                    });
                }
                if let Some(i) = delete_idx {
                    self.config.paste.groups.remove(i);
                    self.dirty = true;
                }
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.add_sized(
                    [200.0, 24.0],
                    egui::TextEdit::singleline(&mut self.new_group_name)
                        .hint_text(if zh { "输入新分组名称..." } else { "New group name..." }),
                );
                if ui.button(if zh { "+ 新建分组" } else { "+ Add Group" }).clicked() {
                    let name = self.new_group_name.trim().to_string();
                    if !name.is_empty() && !self.config.paste.groups.contains(&name) {
                        self.config.paste.groups.push(name);
                        self.new_group_name.clear();
                        self.dirty = true;
                    }
                }
            });
        });
    }

    fn ui_cheatsheet(&self, ui: &mut egui::Ui) {
        let zh = self.zh();
        ui.heading(if zh { "OpenSnipaste 快捷键速查" } else { "Shortcut Cheatsheet" });
        ui.add_space(10.0);

        let sections: &[(&str, &[(&str, &str)])] = &[
            (
                if zh { "截屏阶段 (Snip)" } else { "Snipping" },
                &[
                    ("F1 / Shift+F1", "开始截屏 / 框选后松手直接复制"),
                    ("Ctrl+F1 / Ctrl+Shift+F1", "延时截屏 / 重复上次选区"),
                    ("W / A / S / D", "1px 精细移动鼠标光标 (按住 Shift 为 10px)"),
                    ("方向键 / Ctrl+方向键", "移动选区 / 调整选区边界"),
                    ("滚轮 / Tab (未框选时)", "逐层切换 UI Automation 父子界面元素"),
                    ("Shift / C", "切换放大镜色值格式 (HEX/RGB/HSL) / 复制当前像素色值"),
                    (",  /  .", "回溯上一条 / 下一条历史截图并二次编辑"),
                    ("Ctrl+T / F3", "将当前选区原地贴到屏幕顶层"),
                    ("Enter / 双击", "复制到剪贴板并完成"),
                    ("Ctrl+S / Ctrl+Shift+S", "另存为 / 快速保存到指定目录"),
                    ("1~8 / T / N / E", "矩形、椭圆、直线、箭头、画笔、记号笔、马赛克、模糊、文字、序号、橡皮擦"),
                    ("Ctrl+Z / Ctrl+Y / Delete", "撤销 / 重做 / 删除选中的矢量标注"),
                ],
            ),
            (
                if zh { "贴图阶段 (Paste / Pin)" } else { "Floating Pins" },
                &[
                    ("F3", "智能贴图（剪贴板图片、GIF 动图、纯文本便签、色值色卡）"),
                    ("Shift + F3", "一键隐藏 / 显示全部贴图"),
                    ("鼠标滚轮 / Ctrl+滚轮", "10%–1000% 围绕光标缩放 / 调节透明度"),
                    ("1 / 2 / 3 / 4 / 0", "逆时针旋转 / 顺时针旋转 / 水平翻转 / 垂直翻转 / 重置"),
                    ("Shift + 双击", "切换紧凑缩略图模式"),
                    ("Space", "在悬浮贴图上直接开启 / 退出二次标注模式"),
                    ("X / 全局 F4", "单张贴图鼠标穿透 / 全局所有贴图鼠标穿透"),
                    ("按住 Alt + 悬停 / Alt+C", "在贴图上实时取色 / 复制色值"),
                    ("方向键 / Esc / 双击", "1px 微调贴图位置 / 关闭当前贴图"),
                ],
            ),
        ];

        for &(title, rows) in sections {
            Self::section_card(ui, title, |ui| {
                egui::Grid::new(title).num_columns(2).striped(true).spacing([24.0, 6.0]).show(ui, |ui| {
                    for &(key, desc) in rows {
                        ui.label(RichText::new(key).monospace().strong().color(Color32::from_rgb(72, 185, 255)));
                        ui.label(desc);
                        ui.end_row();
                    }
                });
            });
        }
        let _ = Vec2::ZERO;
    }
}
