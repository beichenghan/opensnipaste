use crate::annotation::{AnnotationDoc, AnnotationItem, ToolKind, ToolStyle};
use crate::clipboard::{copy_image_to_clipboard, copy_text_to_clipboard, read_clipboard, ClipboardContent};
use crate::config::{to_wide, AppConfig};
use crate::render::{
    compose_pin_with_shadow, draw_text, fill_rect, fill_rounded_rect, format_color,
    render_color_card, render_text_card, stroke_rect, stroke_rounded_rect,
    update_layered_window_pixmap, RgbaImage,
};
use crate::snip::open_save_image_dialog;
use std::cell::RefCell;
use std::collections::HashMap;
use tiny_skia::{Pixmap, Transform};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_DOWN, VK_ESCAPE,
    VK_LEFT, VK_MENU, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    GetCursorPos, GetSystemMetrics, GetWindowLongW, KillTimer, LoadCursorW, RegisterClassW,
    SetCursor, SetForegroundWindow, SetTimer, SetWindowLongW, ShowWindow, TrackPopupMenu,
    CS_DBLCLKS, GWL_EXSTYLE, IDC_ARROW, IDC_CROSS, IDC_SIZEALL, MF_CHECKED, MF_POPUP, MF_SEPARATOR,
    MF_STRING, MF_UNCHECKED, SM_CXSCREEN, SM_CYSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SW_HIDE, SW_SHOWNA, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, TPM_TOPALIGN, WM_KEYDOWN,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

const GIF_TIMER_ID: usize = 9001;

// Pin context menu command IDs
const PM_COPY: u32 = 3001;
const PM_SAVE: u32 = 3002;
const PM_QUICK_SAVE: u32 = 3003;
const PM_TOGGLE_EDIT: u32 = 3004;
const PM_OCR: u32 = 3005;
const PM_ZOOM_50: u32 = 3010;
const PM_ZOOM_100: u32 = 3011;
const PM_ZOOM_150: u32 = 3012;
const PM_ZOOM_200: u32 = 3013;
const PM_RESET: u32 = 3014;
const PM_ALPHA_100: u32 = 3020;
const PM_ALPHA_80: u32 = 3021;
const PM_ALPHA_60: u32 = 3022;
const PM_ALPHA_40: u32 = 3023;
const PM_ALPHA_20: u32 = 3024;
const PM_ROT_CW: u32 = 3030;
const PM_ROT_CCW: u32 = 3031;
const PM_FLIP_H: u32 = 3032;
const PM_FLIP_V: u32 = 3033;
const PM_THUMBNAIL: u32 = 3040;
const PM_CLICK_THROUGH: u32 = 3041;
const PM_SHADOW: u32 = 3042;
const PM_CLOSE: u32 = 3050;
const PM_CLOSE_ALL: u32 = 3051;
const PM_GROUP_BASE: u32 = 3100;

pub struct PinWindow {
    #[allow(dead_code)]
    pub id: u64,
    pub hwnd: HWND,
    pub group: String,
    pub base_image: RgbaImage,
    pub gif_frames: Option<Vec<(RgbaImage, u32)>>,
    pub gif_index: usize,
    pub x: i32, // Content top-left in virtual screen coords (excluding shadow pad)
    pub y: i32,
    pub pad_x: i32,
    pub pad_y: i32,
    pub zoom: f32,
    pub opacity: f32,
    pub show_shadow: bool,
    pub smooth_scaling: bool,
    pub thumbnail_mode: bool,
    pub thumbnail_size: u32,
    pub click_through: bool,
    pub visible: bool,
    // Inline annotation mode (Space toggles!)
    pub edit_mode: bool,
    pub active_tool: ToolKind,
    pub style: ToolStyle,
    pub annotations: AnnotationDoc,
    pub draft_item: Option<AnnotationItem>,
    // Drag / hover state
    pub dragging_move: bool,
    pub drag_start_screen: (i32, i32),
    pub drag_start_pos: (i32, i32),
    pub drawing_stroke: bool,
    pub hover_local: Option<(i32, i32)>,
}

struct PinManagerState {
    next_id: u64,
    pins: HashMap<isize, PinWindow>, // hwnd raw -> PinWindow
    all_hidden: bool,
    global_click_through: bool,
    config: AppConfig,
    class_registered: bool,
}

impl Default for PinManagerState {
    fn default() -> Self {
        Self {
            next_id: 1,
            pins: HashMap::new(),
            all_hidden: false,
            global_click_through: false,
            config: AppConfig::default(),
            class_registered: false,
        }
    }
}

thread_local! {
    static PIN_MGR: RefCell<PinManagerState> = RefCell::new(PinManagerState::default());
    static PIN_OCR_CB: RefCell<Option<Box<dyn Fn(RgbaImage)>>> = const { RefCell::new(None) };
}

pub fn set_pin_ocr_handler(cb: Box<dyn Fn(RgbaImage)>) {
    PIN_OCR_CB.with(|c| {
        *c.borrow_mut() = Some(cb);
    });
}

fn trigger_pin_ocr(hwnd: HWND) {
    let img = PIN_MGR.with(|m| {
        m.borrow()
            .pins
            .get(&(hwnd.0 as isize))
            .map(|p| p.export_annotated_image())
    });
    if let Some(img) = img {
        PIN_OCR_CB.with(|c| {
            if let Some(cb) = c.borrow().as_ref() {
                cb(img);
            }
        });
    }
}

pub fn sync_pin_config(cfg: &AppConfig) {
    PIN_MGR.with(|m| {
        m.borrow_mut().config = cfg.clone();
    });
}

pub fn pin_count() -> usize {
    PIN_MGR.with(|m| m.borrow().pins.len())
}

pub fn are_pins_hidden() -> bool {
    PIN_MGR.with(|m| m.borrow().all_hidden)
}

pub fn is_click_through_active() -> bool {
    PIN_MGR.with(|m| m.borrow().global_click_through)
}

fn ensure_pin_class() {
    PIN_MGR.with(|m| {
        let mut mgr = m.borrow_mut();
        if mgr.class_registered {
            return;
        }
        let cls = to_wide("OpenSnipastePinWindow");
        let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };
        let wc = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(pin_wnd_proc),
            hInstance: hinst.into(),
            hCursor: unsafe { LoadCursorW(None, IDC_SIZEALL).unwrap_or_default() },
            lpszClassName: PCWSTR(cls.as_ptr()),
            ..Default::default()
        };
        unsafe {
            RegisterClassW(&wc);
        }
        mgr.class_registered = true;
    });
}

pub fn create_pin_from_image(img: RgbaImage, screen_x: i32, screen_y: i32, cfg: &AppConfig) {
    create_pin_internal(img, None, screen_x, screen_y, cfg);
}

pub fn create_pin_from_clipboard(cfg: &AppConfig) -> Option<&'static str> {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    match read_clipboard() {
        ClipboardContent::Image(img) => {
            let x = pt.x - (img.width as i32 / 2);
            let y = pt.y - (img.height as i32 / 2);
            create_pin_internal(img, None, x, y, cfg);
            Some("image")
        }
        ClipboardContent::AnimatedGif { frames } => {
            if let Some((first, _)) = frames.first() {
                let x = pt.x - (first.width as i32 / 2);
                let y = pt.y - (first.height as i32 / 2);
                let first_clone = first.clone();
                create_pin_internal(first_clone, Some(frames), x, y, cfg);
                Some("gif")
            } else {
                None
            }
        }
        ClipboardContent::Color { r, g, b, a, original } => {
            let img = render_color_card(r, g, b, a, &original);
            let x = pt.x - (img.width as i32 / 2);
            let y = pt.y - (img.height as i32 / 2);
            create_pin_internal(img, None, x, y, cfg);
            Some("color")
        }
        ClipboardContent::Text(txt) => {
            let img = render_text_card(
                &txt,
                cfg.paste.text_font_size,
                cfg.paste.text_fg_color,
                cfg.paste.text_bg_color,
                cfg.paste.text_max_width,
            );
            let x = pt.x - (img.width as i32 / 2);
            let y = pt.y - (img.height as i32 / 2);
            create_pin_internal(img, None, x, y, cfg);
            Some("text")
        }
        ClipboardContent::Empty => None,
    }
}

fn create_pin_internal(
    img: RgbaImage,
    gif_frames: Option<Vec<(RgbaImage, u32)>>,
    screen_x: i32,
    screen_y: i32,
    cfg: &AppConfig,
) {
    ensure_pin_class();
    let cls = to_wide("OpenSnipastePinWindow");
    let title = to_wide("OpenSnipaste Pin");
    let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };

    let hwnd = match unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            PCWSTR(cls.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_POPUP,
            screen_x,
            screen_y,
            img.width.max(16) as i32,
            img.height.max(16) as i32,
            None,
            None,
            hinst,
            None,
        )
    } {
        Ok(h) => h,
        Err(_) => return,
    };

    let first_delay = gif_frames
        .as_ref()
        .and_then(|f| f.first().map(|(_, d)| *d));

    PIN_MGR.with(|m| {
        let mut mgr = m.borrow_mut();
        mgr.config = cfg.clone();
        mgr.all_hidden = false;
        let id = mgr.next_id;
        mgr.next_id += 1;

        let mut pin = PinWindow {
            id,
            hwnd,
            group: cfg.paste.active_group.clone(),
            base_image: img,
            gif_frames,
            gif_index: 0,
            x: screen_x,
            y: screen_y,
            pad_x: 0,
            pad_y: 0,
            zoom: 1.0,
            opacity: cfg.paste.default_opacity.clamp(0.1, 1.0),
            show_shadow: cfg.paste.show_shadow,
            smooth_scaling: cfg.paste.smooth_scaling,
            thumbnail_mode: false,
            thumbnail_size: cfg.paste.thumbnail_size,
            click_through: false,
            visible: true,
            edit_mode: false,
            active_tool: ToolKind::Arrow,
            style: ToolStyle::default(),
            annotations: AnnotationDoc::default(),
            draft_item: None,
            dragging_move: false,
            drag_start_screen: (0, 0),
            drag_start_pos: (0, 0),
            drawing_stroke: false,
            hover_local: None,
        };
        pin.redraw();
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNA);
            if let Some(delay) = first_delay {
                let _ = SetTimer(hwnd, GIF_TIMER_ID, delay.max(20), None);
            }
        }
        mgr.pins.insert(hwnd.0 as isize, pin);
    });
}

pub fn toggle_hide_show_all_pins() {
    PIN_MGR.with(|m| {
        let mut mgr = m.borrow_mut();
        mgr.all_hidden = !mgr.all_hidden;
        let hide = mgr.all_hidden;
        let active_group = mgr.config.paste.active_group.clone();
        for pin in mgr.pins.values_mut() {
            let should_show = !hide && pin.group == active_group;
            pin.visible = should_show;
            unsafe {
                let _ = ShowWindow(pin.hwnd, if should_show { SW_SHOWNA } else { SW_HIDE });
            }
        }
    });
}

pub fn switch_active_group(group: &str) {
    PIN_MGR.with(|m| {
        let mut mgr = m.borrow_mut();
        mgr.config.paste.active_group = group.to_string();
        mgr.all_hidden = false;
        for pin in mgr.pins.values_mut() {
            let show = pin.group == group;
            pin.visible = show;
            unsafe {
                let _ = ShowWindow(pin.hwnd, if show { SW_SHOWNA } else { SW_HIDE });
            }
        }
    });
}

pub fn toggle_global_click_through() -> bool {
    PIN_MGR.with(|m| {
        let mut mgr = m.borrow_mut();
        mgr.global_click_through = !mgr.global_click_through;
        let active = mgr.global_click_through;
        for pin in mgr.pins.values_mut() {
            pin.set_click_through(active);
            pin.redraw();
        }
        active
    })
}

pub fn destroy_all_pins() {
    let hwnds: Vec<HWND> = PIN_MGR.with(|m| {
        let mut mgr = m.borrow_mut();
        let list: Vec<HWND> = mgr.pins.values().map(|p| p.hwnd).collect();
        mgr.pins.clear();
        mgr.global_click_through = false;
        list
    });
    for h in hwnds {
        unsafe {
            let _ = KillTimer(h, GIF_TIMER_ID);
            let _ = DestroyWindow(h);
        }
    }
}

fn destroy_pin(hwnd: HWND) {
    PIN_MGR.with(|m| {
        m.borrow_mut().pins.remove(&(hwnd.0 as isize));
    });
    unsafe {
        let _ = KillTimer(hwnd, GIF_TIMER_ID);
        let _ = DestroyWindow(hwnd);
    }
}

impl PinWindow {
    fn current_source_image(&self) -> &RgbaImage {
        if let Some(frames) = &self.gif_frames {
            if let Some((img, _)) = frames.get(self.gif_index) {
                return img;
            }
        }
        &self.base_image
    }

    fn export_annotated_image(&self) -> RgbaImage {
        let src = self.current_source_image();
        let Some(mut pm) = src.to_pixmap() else {
            return src.clone();
        };
        let clean = pm.clone();
        self.annotations
            .render_all(&mut pm, 0.0, 0.0, Some(&clean), self.draft_item.as_ref());
        RgbaImage::from_pixmap(&pm)
    }

    fn display_size(&self) -> (u32, u32) {
        if self.thumbnail_mode {
            let s = self.thumbnail_size.clamp(48, 300);
            return (s, s);
        }
        let src = self.current_source_image();
        let w = ((src.width as f32) * self.zoom).round().max(16.0) as u32;
        let h = ((src.height as f32) * self.zoom).round().max(16.0) as u32;
        (w, h)
    }

    fn set_click_through(&mut self, enable: bool) {
        self.click_through = enable;
        unsafe {
            let mut ex = GetWindowLongW(self.hwnd, GWL_EXSTYLE) as u32;
            if enable {
                ex |= WS_EX_TRANSPARENT.0;
            } else {
                ex &= !WS_EX_TRANSPARENT.0;
            }
            SetWindowLongW(self.hwnd, GWL_EXSTYLE, ex as i32);
        }
    }

    fn redraw(&mut self) {
        let annotated = self.export_annotated_image();
        let (dw, dh) = self.display_size();

        let content_pm = if self.thumbnail_mode {
            // Center-cropped rounded square thumbnail
            let side = annotated.width.min(annotated.height);
            let cx = (annotated.width - side) / 2;
            let cy = (annotated.height - side) / 2;
            let sq = annotated.crop(cx as i32, cy as i32, side as i32, side as i32);
            let scaled = sq.resize(dw, dh, true);
            let mut pm = scaled.to_pixmap().unwrap_or_else(|| Pixmap::new(dw, dh).unwrap());
            stroke_rounded_rect(&mut pm, 1.0, 1.0, dw as f32 - 2.0, dh as f32 - 2.0, 6.0, [255, 255, 255, 220], 2.0);
            pm
        } else {
            // Crisp pixel-nearest when zoomed in > 200%, smooth otherwise
            let smooth = self.smooth_scaling && self.zoom <= 2.0;
            let scaled = annotated.resize(dw, dh, smooth);
            scaled
                .to_pixmap()
                .unwrap_or_else(|| Pixmap::new(dw.max(1), dh.max(1)).unwrap())
        };

        let mut content_with_hud = content_pm;

        // If Alt held while hovering, show live pixel color picker HUD on pin!
        if !self.thumbnail_mode && is_key_down(VK_MENU.0) {
            if let Some((lx, ly)) = self.hover_local {
                let ix = ((lx as f32) / self.zoom) as i32;
                let iy = ((ly as f32) / self.zoom) as i32;
                let px = annotated.get_pixel(ix, iy);
                let txt = format_color(px[0], px[1], px[2], "HEX");
                fill_rounded_rect(&mut content_with_hud, 6.0, 6.0, 118.0, 26.0, 4.0, [22, 24, 28, 225]);
                fill_rect(&mut content_with_hud, 12.0, 12.0, 14.0, 14.0, [px[0], px[1], px[2], 255]);
                stroke_rect(&mut content_with_hud, 12.0, 12.0, 14.0, 14.0, [255, 255, 255, 200], 1.0);
                draw_text(&mut content_with_hud, 32.0, 11.0, &txt, 13.0, [245, 248, 252, 255], true, true, false);
            }
        }

        // Edit mode status badge
        if self.edit_mode && !self.thumbnail_mode {
            let label = match self.active_tool {
                ToolKind::Rect => "标注: 矩形 (1-8切换, Space退出)",
                ToolKind::Ellipse => "标注: 椭圆 (1-8切换, Space退出)",
                ToolKind::Line => "标注: 直线 (1-8切换, Space退出)",
                ToolKind::Arrow => "标注: 箭头 (1-8切换, Space退出)",
                ToolKind::Pencil => "标注: 画笔 (1-8切换, Space退出)",
                ToolKind::Marker => "标注: 记号笔 (1-8切换, Space退出)",
                ToolKind::Mosaic => "标注: 马赛克 (1-8切换, Space退出)",
                ToolKind::Blur => "标注: 模糊 (1-8切换, Space退出)",
                ToolKind::Eraser => "标注: 橡皮擦 (1-8切换, Space退出)",
                _ => "标注模式 (1-8切换工具, Space退出)",
            };
            let bw = (content_with_hud.width() as f32 - 12.0).clamp(160.0, 260.0);
            fill_rounded_rect(&mut content_with_hud, 6.0, 6.0, bw, 24.0, 4.0, [24, 144, 255, 220]);
            draw_text(&mut content_with_hud, 12.0, 10.0, label, 11.5, [255, 255, 255, 255], false, false, false);
        }

        let border = if self.edit_mode {
            Some([32, 160, 255, 255])
        } else if self.click_through {
            Some([255, 180, 40, 220])
        } else {
            None
        };

        let (composed, pad_x, pad_y) =
            compose_pin_with_shadow(&content_with_hud, self.show_shadow, border);
        self.pad_x = pad_x;
        self.pad_y = pad_y;

        let alpha_u8 = (self.opacity.clamp(0.1, 1.0) * 255.0).round() as u8;
        let _ = Transform::identity();
        update_layered_window_pixmap(
            self.hwnd,
            self.x - pad_x,
            self.y - pad_y,
            &composed,
            alpha_u8,
        );
    }

    fn apply_transform<F: Fn(&RgbaImage) -> RgbaImage>(&mut self, f: F) {
        self.base_image = f(&self.base_image);
        if let Some(frames) = &mut self.gif_frames {
            for (img, _) in frames.iter_mut() {
                *img = f(img);
            }
        }
        self.annotations = AnnotationDoc::default();
        self.redraw();
    }
}

fn is_key_down(vk: u16) -> bool {
    unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

fn show_pin_context_menu(hwnd: HWND) {
    let info = PIN_MGR.with(|m| {
        let mgr = m.borrow();
        let pin = mgr.pins.get(&(hwnd.0 as isize))?;
        Some((
            mgr.config.clone(),
            pin.edit_mode,
            pin.thumbnail_mode,
            pin.click_through,
            pin.show_shadow,
            pin.group.clone(),
        ))
    });
    let Some((cfg, edit_mode, thumb, ct, shadow, cur_group)) = info else {
        return;
    };
    let zh = cfg.is_zh();

    let cmd = unsafe {
        let Ok(hmenu) = CreatePopupMenu() else {
            return;
        };
        let add = |m: windows::Win32::UI::WindowsAndMessaging::HMENU,
                   id: u32,
                   label: &str,
                   checked: bool| {
            let w = to_wide(label);
            let flags = MF_STRING | if checked { MF_CHECKED } else { MF_UNCHECKED };
            let _ = AppendMenuW(m, flags, id as usize, PCWSTR(w.as_ptr()));
        };
        let sep = |m: windows::Win32::UI::WindowsAndMessaging::HMENU| {
            let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
        };

        add(hmenu, PM_OCR, if zh { "图片转文字 (OCR)\tO" } else { "Image to Text (OCR)\tO" }, false);
        sep(hmenu);
        add(hmenu, PM_COPY, if zh { "复制图像\tCtrl+C" } else { "Copy Image\tCtrl+C" }, false);
        add(hmenu, PM_SAVE, if zh { "另存为...\tCtrl+S" } else { "Save As...\tCtrl+S" }, false);
        add(hmenu, PM_QUICK_SAVE, if zh { "快速保存\tCtrl+Shift+S" } else { "Quick Save\tCtrl+Shift+S" }, false);
        sep(hmenu);
        add(hmenu, PM_TOGGLE_EDIT, if zh { "标注模式\tSpace" } else { "Annotate Mode\tSpace" }, edit_mode);
        add(hmenu, PM_THUMBNAIL, if zh { "缩略图模式\tShift+双击" } else { "Thumbnail Mode" }, thumb);
        add(hmenu, PM_CLICK_THROUGH, if zh { "鼠标穿透\tX" } else { "Click-Through\tX" }, ct);
        add(hmenu, PM_SHADOW, if zh { "窗口阴影" } else { "Window Shadow" }, shadow);
        sep(hmenu);

        // Zoom submenu
        if let Ok(hz) = CreatePopupMenu() {
            add(hz, PM_ZOOM_50, "50%", false);
            add(hz, PM_ZOOM_100, "100%", false);
            add(hz, PM_ZOOM_150, "150%", false);
            add(hz, PM_ZOOM_200, "200%", false);
            add(hz, PM_RESET, if zh { "重置\t0" } else { "Reset\t0" }, false);
            let lbl = to_wide(if zh { "缩放" } else { "Zoom" });
            let _ = AppendMenuW(hmenu, MF_POPUP, hz.0 as usize, PCWSTR(lbl.as_ptr()));
        }

        // Opacity submenu
        if let Ok(ha) = CreatePopupMenu() {
            add(ha, PM_ALPHA_100, "100%", false);
            add(ha, PM_ALPHA_80, "80%", false);
            add(ha, PM_ALPHA_60, "60%", false);
            add(ha, PM_ALPHA_40, "40%", false);
            add(ha, PM_ALPHA_20, "20%", false);
            let lbl = to_wide(if zh { "不透明度" } else { "Opacity" });
            let _ = AppendMenuW(hmenu, MF_POPUP, ha.0 as usize, PCWSTR(lbl.as_ptr()));
        }

        // Transform submenu
        if let Ok(ht) = CreatePopupMenu() {
            add(ht, PM_ROT_CW, if zh { "顺时针旋转 90°\t2" } else { "Rotate 90° CW\t2" }, false);
            add(ht, PM_ROT_CCW, if zh { "逆时针旋转 90°\t1" } else { "Rotate 90° CCW\t1" }, false);
            add(ht, PM_FLIP_H, if zh { "水平翻转\t3" } else { "Flip Horizontal\t3" }, false);
            add(ht, PM_FLIP_V, if zh { "垂直翻转\t4" } else { "Flip Vertical\t4" }, false);
            let lbl = to_wide(if zh { "旋转 / 翻转" } else { "Transform" });
            let _ = AppendMenuW(hmenu, MF_POPUP, ht.0 as usize, PCWSTR(lbl.as_ptr()));
        }

        // Group submenu
        if let Ok(hg) = CreatePopupMenu() {
            for (i, g) in cfg.paste.groups.iter().enumerate().take(50) {
                add(hg, PM_GROUP_BASE + i as u32, g, g == &cur_group);
            }
            let lbl = to_wide(if zh { "移动到分组" } else { "Move to Group" });
            let _ = AppendMenuW(hmenu, MF_POPUP, hg.0 as usize, PCWSTR(lbl.as_ptr()));
        }

        sep(hmenu);
        add(hmenu, PM_CLOSE, if zh { "关闭贴图\tEsc" } else { "Close Pin\tEsc" }, false);
        add(hmenu, PM_CLOSE_ALL, if zh { "销毁所有贴图" } else { "Destroy All Pins" }, false);

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let c = TrackPopupMenu(
            hmenu,
            TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        );
        let _ = DestroyMenu(hmenu);
        c.0 as u32
    };

    match cmd {
        0 => {}
        PM_OCR => trigger_pin_ocr(hwnd),
        PM_COPY => {
            PIN_MGR.with(|m| {
                if let Some(pin) = m.borrow().pins.get(&(hwnd.0 as isize)) {
                    let img = pin.export_annotated_image();
                    let _ = copy_image_to_clipboard(&img);
                }
            });
        }
        PM_SAVE => {
            let img = PIN_MGR.with(|m| {
                m.borrow()
                    .pins
                    .get(&(hwnd.0 as isize))
                    .map(|p| p.export_annotated_image())
            });
            if let Some(img) = img {
                if let Some(path) = open_save_image_dialog(hwnd, &cfg) {
                    let _ = img.save_to_path(&path, cfg.output.jpeg_quality);
                }
            }
        }
        PM_QUICK_SAVE => {
            PIN_MGR.with(|m| {
                if let Some(pin) = m.borrow().pins.get(&(hwnd.0 as isize)) {
                    let img = pin.export_annotated_image();
                    let path = cfg.quick_save_path();
                    let _ = img.save_to_path(&path, cfg.output.jpeg_quality);
                }
            });
        }
        PM_TOGGLE_EDIT => {
            PIN_MGR.with(|m| {
                if let Some(pin) = m.borrow_mut().pins.get_mut(&(hwnd.0 as isize)) {
                    pin.edit_mode = !pin.edit_mode;
                    pin.redraw();
                }
            });
        }
        PM_THUMBNAIL => {
            PIN_MGR.with(|m| {
                if let Some(pin) = m.borrow_mut().pins.get_mut(&(hwnd.0 as isize)) {
                    pin.thumbnail_mode = !pin.thumbnail_mode;
                    pin.redraw();
                }
            });
        }
        PM_CLICK_THROUGH => {
            PIN_MGR.with(|m| {
                if let Some(pin) = m.borrow_mut().pins.get_mut(&(hwnd.0 as isize)) {
                    let next = !pin.click_through;
                    pin.set_click_through(next);
                    pin.redraw();
                }
            });
        }
        PM_SHADOW => {
            PIN_MGR.with(|m| {
                if let Some(pin) = m.borrow_mut().pins.get_mut(&(hwnd.0 as isize)) {
                    pin.show_shadow = !pin.show_shadow;
                    pin.redraw();
                }
            });
        }
        PM_ZOOM_50 | PM_ZOOM_100 | PM_ZOOM_150 | PM_ZOOM_200 => {
            let z = match cmd {
                PM_ZOOM_50 => 0.5,
                PM_ZOOM_150 => 1.5,
                PM_ZOOM_200 => 2.0,
                _ => 1.0,
            };
            PIN_MGR.with(|m| {
                if let Some(pin) = m.borrow_mut().pins.get_mut(&(hwnd.0 as isize)) {
                    pin.zoom = z;
                    pin.thumbnail_mode = false;
                    pin.redraw();
                }
            });
        }
        PM_RESET => {
            PIN_MGR.with(|m| {
                if let Some(pin) = m.borrow_mut().pins.get_mut(&(hwnd.0 as isize)) {
                    pin.zoom = 1.0;
                    pin.opacity = 1.0;
                    pin.thumbnail_mode = false;
                    pin.redraw();
                }
            });
        }
        PM_ALPHA_100 | PM_ALPHA_80 | PM_ALPHA_60 | PM_ALPHA_40 | PM_ALPHA_20 => {
            let a = match cmd {
                PM_ALPHA_80 => 0.8,
                PM_ALPHA_60 => 0.6,
                PM_ALPHA_40 => 0.4,
                PM_ALPHA_20 => 0.2,
                _ => 1.0,
            };
            PIN_MGR.with(|m| {
                if let Some(pin) = m.borrow_mut().pins.get_mut(&(hwnd.0 as isize)) {
                    pin.opacity = a;
                    pin.redraw();
                }
            });
        }
        PM_ROT_CW => {
            PIN_MGR.with(|m| {
                if let Some(pin) = m.borrow_mut().pins.get_mut(&(hwnd.0 as isize)) {
                    pin.apply_transform(|img| img.rotate90_cw());
                }
            });
        }
        PM_ROT_CCW => {
            PIN_MGR.with(|m| {
                if let Some(pin) = m.borrow_mut().pins.get_mut(&(hwnd.0 as isize)) {
                    pin.apply_transform(|img| img.rotate90_ccw());
                }
            });
        }
        PM_FLIP_H => {
            PIN_MGR.with(|m| {
                if let Some(pin) = m.borrow_mut().pins.get_mut(&(hwnd.0 as isize)) {
                    pin.apply_transform(|img| img.flip_h());
                }
            });
        }
        PM_FLIP_V => {
            PIN_MGR.with(|m| {
                if let Some(pin) = m.borrow_mut().pins.get_mut(&(hwnd.0 as isize)) {
                    pin.apply_transform(|img| img.flip_v());
                }
            });
        }
        PM_CLOSE => destroy_pin(hwnd),
        PM_CLOSE_ALL => destroy_all_pins(),
        c if c >= PM_GROUP_BASE && c < PM_GROUP_BASE + 50 => {
            let idx = (c - PM_GROUP_BASE) as usize;
            if let Some(grp) = cfg.paste.groups.get(idx) {
                PIN_MGR.with(|m| {
                    let mut mgr = m.borrow_mut();
                    let active = mgr.config.paste.active_group.clone();
                    if let Some(pin) = mgr.pins.get_mut(&(hwnd.0 as isize)) {
                        pin.group = grp.clone();
                        let show = pin.group == active;
                        pin.visible = show;
                        unsafe {
                            let _ = ShowWindow(pin.hwnd, if show { SW_SHOWNA } else { SW_HIDE });
                        }
                    }
                });
            }
        }
        _ => {}
    }
}

unsafe extern "system" fn pin_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        0x0053 => return LRESULT(1), // WM_HELP: suppress Windows Help
        WM_TIMER => {
            if wparam.0 == GIF_TIMER_ID {
                PIN_MGR.with(|m| {
                    if let Some(pin) = m.borrow_mut().pins.get_mut(&(hwnd.0 as isize)) {
                        let next_delay = if let Some(frames) = &pin.gif_frames {
                            if !frames.is_empty() {
                                pin.gif_index = (pin.gif_index + 1) % frames.len();
                                Some(frames[pin.gif_index].1.max(20))
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        if let Some(d) = next_delay {
                            pin.redraw();
                            let _ = SetTimer(hwnd, GIF_TIMER_ID, d, None);
                        }
                    }
                });
            }
            return LRESULT(0);
        }
        WM_SETCURSOR => {
            let cur_id = PIN_MGR.with(|m| {
                if let Some(pin) = m.borrow().pins.get(&(hwnd.0 as isize)) {
                    if pin.edit_mode {
                        return IDC_CROSS;
                    }
                    if is_key_down(VK_MENU.0) {
                        return IDC_ARROW;
                    }
                }
                IDC_SIZEALL
            });
            if let Ok(cur) = LoadCursorW(None, cur_id) {
                SetCursor(cur);
            }
            return LRESULT(1);
        }
        WM_LBUTTONDOWN => {
            let _ = SetFocus(hwnd);
            let lx = (lparam.0 & 0xFFFF) as i16 as i32;
            let ly = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);

            PIN_MGR.with(|m| {
                let mut mgr = m.borrow_mut();
                if let Some(pin) = mgr.pins.get_mut(&(hwnd.0 as isize)) {
                    if pin.edit_mode && !pin.thumbnail_mode {
                        let ix = ((lx - pin.pad_x) as f32) / pin.zoom;
                        let iy = ((ly - pin.pad_y) as f32) / pin.zoom;
                        let s = &pin.style;
                        let item = match pin.active_tool {
                            ToolKind::Rect => AnnotationItem::Rect {
                                x1: ix, y1: iy, x2: ix, y2: iy,
                                color: s.color, width: s.stroke_width, filled: s.filled,
                            },
                            ToolKind::Ellipse => AnnotationItem::Ellipse {
                                x1: ix, y1: iy, x2: ix, y2: iy,
                                color: s.color, width: s.stroke_width, filled: s.filled,
                            },
                            ToolKind::Line => AnnotationItem::Line {
                                x1: ix, y1: iy, x2: ix, y2: iy,
                                color: s.color, width: s.stroke_width,
                            },
                            ToolKind::Arrow => AnnotationItem::Arrow {
                                x1: ix, y1: iy, x2: ix, y2: iy,
                                color: s.color, width: s.stroke_width,
                            },
                            ToolKind::Pencil => AnnotationItem::Freehand {
                                points: vec![(ix, iy)],
                                color: s.color,
                                alpha: 255,
                                width: s.stroke_width,
                            },
                            ToolKind::Marker => AnnotationItem::Freehand {
                                points: vec![(ix, iy)],
                                color: s.color,
                                alpha: 105,
                                width: (s.stroke_width * 4.0).max(12.0),
                            },
                            ToolKind::Mosaic => AnnotationItem::MosaicBrush {
                                points: vec![(ix, iy)],
                                radius: 14.0,
                                block: 10,
                            },
                            ToolKind::Blur => AnnotationItem::BlurBrush {
                                points: vec![(ix, iy)],
                                radius: 14.0,
                                strength: 8,
                            },
                            ToolKind::Eraser => AnnotationItem::EraserStroke {
                                points: vec![(ix, iy)],
                                radius: 14.0,
                            },
                            _ => AnnotationItem::Arrow {
                                x1: ix, y1: iy, x2: ix, y2: iy,
                                color: s.color, width: s.stroke_width,
                            },
                        };
                        pin.draft_item = Some(item);
                        pin.drawing_stroke = true;
                        SetCapture(hwnd);
                        pin.redraw();
                    } else {
                        pin.dragging_move = true;
                        pin.drag_start_screen = (pt.x, pt.y);
                        pin.drag_start_pos = (pin.x, pin.y);
                        SetCapture(hwnd);
                    }
                }
            });
            return LRESULT(0);
        }
        WM_MOUSEMOVE => {
            let lx = (lparam.0 & 0xFFFF) as i16 as i32;
            let ly = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);

            PIN_MGR.with(|m| {
                let mut mgr = m.borrow_mut();
                let snap = mgr.config.paste.snap_to_edges;
                if let Some(pin) = mgr.pins.get_mut(&(hwnd.0 as isize)) {
                    if pin.dragging_move {
                        let mut nx = pin.drag_start_pos.0 + (pt.x - pin.drag_start_screen.0);
                        let mut ny = pin.drag_start_pos.1 + (pt.y - pin.drag_start_screen.1);
                        if snap {
                            let sx = GetSystemMetrics(SM_XVIRTUALSCREEN);
                            let sy = GetSystemMetrics(SM_YVIRTUALSCREEN);
                            let sw = GetSystemMetrics(SM_CXSCREEN);
                            let sh = GetSystemMetrics(SM_CYSCREEN);
                            let (dw, dh) = pin.display_size();
                            if (nx - sx).abs() < 10 { nx = sx; }
                            if (ny - sy).abs() < 10 { ny = sy; }
                            if ((nx + dw as i32) - sw).abs() < 10 { nx = sw - dw as i32; }
                            if ((ny + dh as i32) - sh).abs() < 10 { ny = sh - dh as i32; }
                        }
                        pin.x = nx;
                        pin.y = ny;
                        pin.redraw();
                    } else if pin.drawing_stroke {
                        let ix = ((lx - pin.pad_x) as f32) / pin.zoom;
                        let iy = ((ly - pin.pad_y) as f32) / pin.zoom;
                        match &mut pin.draft_item {
                            Some(
                                AnnotationItem::Rect { x2, y2, .. }
                                | AnnotationItem::Ellipse { x2, y2, .. }
                                | AnnotationItem::Line { x2, y2, .. }
                                | AnnotationItem::Arrow { x2, y2, .. },
                            ) => {
                                *x2 = ix;
                                *y2 = iy;
                            }
                            Some(
                                AnnotationItem::Freehand { points, .. }
                                | AnnotationItem::MosaicBrush { points, .. }
                                | AnnotationItem::BlurBrush { points, .. }
                                | AnnotationItem::EraserStroke { points, .. },
                            ) => {
                                points.push((ix, iy));
                            }
                            _ => {}
                        }
                        pin.redraw();
                    } else if is_key_down(VK_MENU.0) {
                        pin.hover_local = Some((lx - pin.pad_x, ly - pin.pad_y));
                        pin.redraw();
                    } else if pin.hover_local.is_some() {
                        pin.hover_local = None;
                        pin.redraw();
                    }
                }
            });
            return LRESULT(0);
        }
        WM_LBUTTONUP => {
            let _ = ReleaseCapture();
            PIN_MGR.with(|m| {
                if let Some(pin) = m.borrow_mut().pins.get_mut(&(hwnd.0 as isize)) {
                    pin.dragging_move = false;
                    if pin.drawing_stroke {
                        pin.drawing_stroke = false;
                        if let Some(item) = pin.draft_item.take() {
                            pin.annotations.push(item);
                        }
                        pin.redraw();
                    }
                }
            });
            return LRESULT(0);
        }
        WM_LBUTTONDBLCLK => {
            if is_key_down(VK_SHIFT.0) {
                // Shift + Double-click toggles Thumbnail Mode!
                PIN_MGR.with(|m| {
                    if let Some(pin) = m.borrow_mut().pins.get_mut(&(hwnd.0 as isize)) {
                        pin.thumbnail_mode = !pin.thumbnail_mode;
                        pin.redraw();
                    }
                });
                return LRESULT(0);
            }
            let action = PIN_MGR.with(|m| {
                let mgr = m.borrow();
                let pin = mgr.pins.get(&(hwnd.0 as isize))?;
                if pin.edit_mode {
                    return None;
                }
                if pin.thumbnail_mode {
                    return Some("unthumb".to_string());
                }
                Some(mgr.config.paste.double_click_action.clone())
            });
            if let Some(act) = action {
                match act.as_str() {
                    "close" => destroy_pin(hwnd),
                    "thumbnail" | "unthumb" => {
                        PIN_MGR.with(|m| {
                            if let Some(pin) = m.borrow_mut().pins.get_mut(&(hwnd.0 as isize)) {
                                pin.thumbnail_mode = !pin.thumbnail_mode;
                                pin.redraw();
                            }
                        });
                    }
                    "copy" => {
                        PIN_MGR.with(|m| {
                            if let Some(pin) = m.borrow().pins.get(&(hwnd.0 as isize)) {
                                let _ = copy_image_to_clipboard(&pin.export_annotated_image());
                            }
                        });
                    }
                    _ => {}
                }
            }
            return LRESULT(0);
        }
        WM_MBUTTONDOWN => {
            let action = PIN_MGR.with(|m| m.borrow().config.paste.middle_click_action.clone());
            match action.as_str() {
                "close" => destroy_pin(hwnd),
                "thumbnail" => {
                    PIN_MGR.with(|m| {
                        if let Some(pin) = m.borrow_mut().pins.get_mut(&(hwnd.0 as isize)) {
                            pin.thumbnail_mode = !pin.thumbnail_mode;
                            pin.redraw();
                        }
                    });
                }
                _ => {}
            }
            return LRESULT(0);
        }
        WM_RBUTTONUP => {
            show_pin_context_menu(hwnd);
            return LRESULT(0);
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as i32;
            let ctrl = is_key_down(VK_CONTROL.0);
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            PIN_MGR.with(|m| {
                if let Some(pin) = m.borrow_mut().pins.get_mut(&(hwnd.0 as isize)) {
                    if ctrl {
                        // Ctrl + Wheel adjusts Opacity (10% .. 100%)
                        let step = if delta > 0 { 0.08 } else { -0.08 };
                        pin.opacity = (pin.opacity + step).clamp(0.1, 1.0);
                        pin.redraw();
                    } else if !pin.thumbnail_mode {
                        // Wheel zooms smoothly anchored around cursor
                        let old_zoom = pin.zoom;
                        let factor = if delta > 0 { 1.12 } else { 1.0 / 1.12 };
                        let new_zoom = (old_zoom * factor).clamp(0.1, 10.0);
                        let rel_x = (pt.x - pin.x) as f32;
                        let rel_y = (pt.y - pin.y) as f32;
                        let ratio = new_zoom / old_zoom;
                        pin.x = (pt.x as f32 - rel_x * ratio).round() as i32;
                        pin.y = (pt.y as f32 - rel_y * ratio).round() as i32;
                        pin.zoom = new_zoom;
                        pin.redraw();
                    }
                }
            });
            return LRESULT(0);
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            let ctrl = is_key_down(VK_CONTROL.0);
            let shift = is_key_down(VK_SHIFT.0);
            let alt = is_key_down(VK_MENU.0);

            if vk == VK_ESCAPE.0 {
                let exit_edit = PIN_MGR.with(|m| {
                    if let Some(pin) = m.borrow_mut().pins.get_mut(&(hwnd.0 as isize)) {
                        if pin.edit_mode {
                            pin.edit_mode = false;
                            pin.redraw();
                            return true;
                        }
                    }
                    false
                });
                if !exit_edit {
                    destroy_pin(hwnd);
                }
                return LRESULT(0);
            }

            if vk == VK_SPACE.0 {
                PIN_MGR.with(|m| {
                    if let Some(pin) = m.borrow_mut().pins.get_mut(&(hwnd.0 as isize)) {
                        pin.edit_mode = !pin.edit_mode;
                        pin.redraw();
                    }
                });
                return LRESULT(0);
            }

            // Copy color under cursor when Alt+C pressed on pin
            if alt && vk == b'C' as u16 {
                PIN_MGR.with(|m| {
                    if let Some(pin) = m.borrow().pins.get(&(hwnd.0 as isize)) {
                        if let Some((lx, ly)) = pin.hover_local {
                            let img = pin.export_annotated_image();
                            let px = img.get_pixel(
                                ((lx as f32) / pin.zoom) as i32,
                                ((ly as f32) / pin.zoom) as i32,
                            );
                            let _ = copy_text_to_clipboard(&format_color(px[0], px[1], px[2], "HEX"));
                        }
                    }
                });
                return LRESULT(0);
            }

            if !ctrl && !alt && vk == b'O' as u16 {
                let not_editing = PIN_MGR.with(|m| {
                    m.borrow()
                        .pins
                        .get(&(hwnd.0 as isize))
                        .map(|p| !p.edit_mode)
                        .unwrap_or(false)
                });
                if not_editing {
                    trigger_pin_ocr(hwnd);
                    return LRESULT(0);
                }
            }

            if ctrl && vk == b'C' as u16 {
                PIN_MGR.with(|m| {
                    if let Some(pin) = m.borrow().pins.get(&(hwnd.0 as isize)) {
                        let _ = copy_image_to_clipboard(&pin.export_annotated_image());
                    }
                });
                return LRESULT(0);
            }
            if ctrl && shift && vk == b'S' as u16 {
                PIN_MGR.with(|m| {
                    let mgr = m.borrow();
                    if let Some(pin) = mgr.pins.get(&(hwnd.0 as isize)) {
                        let path = mgr.config.quick_save_path();
                        let _ = pin
                            .export_annotated_image()
                            .save_to_path(&path, mgr.config.output.jpeg_quality);
                    }
                });
                return LRESULT(0);
            }
            if ctrl && vk == b'S' as u16 {
                let data = PIN_MGR.with(|m| {
                    let mgr = m.borrow();
                    let pin = mgr.pins.get(&(hwnd.0 as isize))?;
                    Some((pin.export_annotated_image(), mgr.config.clone()))
                });
                if let Some((img, cfg)) = data {
                    if let Some(path) = open_save_image_dialog(hwnd, &cfg) {
                        let _ = img.save_to_path(&path, cfg.output.jpeg_quality);
                    }
                }
                return LRESULT(0);
            }

            PIN_MGR.with(|m| {
                if let Some(pin) = m.borrow_mut().pins.get_mut(&(hwnd.0 as isize)) {
                    if ctrl && vk == b'Z' as u16 {
                        pin.annotations.undo();
                        pin.redraw();
                        return;
                    }
                    if ctrl && vk == b'Y' as u16 {
                        pin.annotations.redo();
                        pin.redraw();
                        return;
                    }
                    if pin.edit_mode {
                        let tool = match vk {
                            x if x == b'1' as u16 => Some(ToolKind::Rect),
                            x if x == b'2' as u16 => Some(ToolKind::Ellipse),
                            x if x == b'3' as u16 => Some(ToolKind::Line),
                            x if x == b'4' as u16 => Some(ToolKind::Arrow),
                            x if x == b'5' as u16 => Some(ToolKind::Pencil),
                            x if x == b'6' as u16 => Some(ToolKind::Marker),
                            x if x == b'7' as u16 => Some(ToolKind::Mosaic),
                            x if x == b'8' as u16 => Some(ToolKind::Blur),
                            x if x == b'E' as u16 => Some(ToolKind::Eraser),
                            _ => None,
                        };
                        if let Some(t) = tool {
                            pin.active_tool = t;
                            pin.redraw();
                            return;
                        }
                    } else {
                        // Classic Snipaste pin transform keys: 1=CCW, 2=CW, 3=FlipH, 4=FlipV, 0=Reset, X=ClickThrough
                        match vk {
                            x if x == b'1' as u16 => pin.apply_transform(|i| i.rotate90_ccw()),
                            x if x == b'2' as u16 => pin.apply_transform(|i| i.rotate90_cw()),
                            x if x == b'3' as u16 => pin.apply_transform(|i| i.flip_h()),
                            x if x == b'4' as u16 => pin.apply_transform(|i| i.flip_v()),
                            x if x == b'0' as u16 => {
                                pin.zoom = 1.0;
                                pin.opacity = 1.0;
                                pin.thumbnail_mode = false;
                                pin.redraw();
                            }
                            x if x == b'X' as u16 => {
                                let next = !pin.click_through;
                                pin.set_click_through(next);
                                pin.redraw();
                            }
                            _ => {}
                        }
                    }

                    // Arrow keys move pin pixel-by-pixel
                    let step = if shift { 10 } else { 1 };
                    let mut moved = true;
                    match vk {
                        x if x == VK_LEFT.0 => pin.x -= step,
                        x if x == VK_RIGHT.0 => pin.x += step,
                        x if x == VK_UP.0 => pin.y -= step,
                        x if x == VK_DOWN.0 => pin.y += step,
                        _ => moved = false,
                    }
                    if moved {
                        pin.redraw();
                    }
                }
            });
            return LRESULT(0);
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}
