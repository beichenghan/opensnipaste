use crate::annotation::{AnnotationDoc, AnnotationItem, ToolKind, ToolStyle, PALETTE_COLORS};
use crate::capture::{capture_screen, CapturedScreen, RectI, UiElementDetector};
use crate::clipboard::{copy_image_to_clipboard, copy_text_to_clipboard};
use crate::config::{to_wide, AppConfig};
use crate::render::{
    blit_pixmap_to_hdc, draw_line, draw_snipaste_arrow, draw_text, fill_circle, fill_rect,
    fill_rounded_rect, format_color, measure_text, stroke_circle, stroke_rect,
    stroke_rounded_rect, RgbaImage,
};
use std::cell::RefCell;
use std::path::PathBuf;
use tiny_skia::{Pixmap, Transform};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::Dialogs::{
    GetSaveFileNameW, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, SetFocus, VK_BACK, VK_CONTROL, VK_DELETE,
    VK_DOWN, VK_ESCAPE, VK_F1, VK_F3, VK_LEFT, VK_MENU, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE,
    VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    GetCursorPos, LoadCursorW, RegisterClassW, SetCursor, SetCursorPos, SetForegroundWindow,
    ShowWindow, TrackPopupMenu, CS_DBLCLKS, IDC_ARROW, IDC_CROSS, IDC_IBEAM, IDC_SIZEALL,
    IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, MF_SEPARATOR, MF_STRING, SW_SHOW,
    TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, TPM_TOPALIGN, WM_CHAR, WM_ERASEBKGND,
    WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_PAINT, WM_RBUTTONDOWN, WM_SETCURSOR, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    WS_VISIBLE,
};

#[derive(Clone)]
pub struct SnipHistoryEntry {
    pub screen: CapturedScreen,
    pub selection: RectI,
    pub annotations: AnnotationDoc,
}

#[derive(Debug, Clone)]
pub enum SnipOutcome {
    Cancelled,
    Copied {
        #[allow(dead_code)]
        image: RgbaImage,
        saved_path: Option<PathBuf>,
    },
    Pinned {
        image: RgbaImage,
        screen_x: i32,
        screen_y: i32,
    },
    Saved {
        path: PathBuf,
        image: RgbaImage,
    },
    Ocr {
        image: RgbaImage,
    },
    ColorCopied {
        text: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum DragMode {
    None,
    CreatingSelection { start_x: i32, start_y: i32 },
    MovingSelection { offset_x: i32, offset_y: i32 },
    ResizingHandle { handle: usize },
    DrawingTool { start_x: f32, start_y: f32 },
    MovingAnnotation { idx: usize, last_x: f32, last_y: f32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolbarAction {
    Tool(ToolKind),
    Undo,
    Redo,
    Save,
    QuickSave,
    Pin,
    Ocr,
    Cancel,
    Copy,
}

struct ToolbarButton {
    rect: RectI,
    action: ToolbarAction,
    tooltip_zh: &'static str,
    tooltip_en: &'static str,
}

struct SubBarControl {
    rect: RectI,
    kind: SubControlKind,
}

#[derive(Debug, Clone, Copy)]
enum SubControlKind {
    Color([u8; 3]),
    Thickness(f32),
    ToggleFilled,
    TogglePrivacyMode,
    ToggleBold,
}

struct TextDraft {
    x: f32,
    y: f32,
    text: String,
}

struct SnipState {
    hwnd: HWND,
    config: AppConfig,
    instant_copy_mode: bool,
    screen: CapturedScreen,
    base_pixmap: Pixmap,
    dimmed_pixmap: Pixmap,
    detector: UiElementDetector,
    detect_candidates: Vec<RectI>,
    detect_depth: usize,
    selection: Option<RectI>,
    selection_confirmed: bool,
    drag: DragMode,
    mouse_x: i32,
    mouse_y: i32,
    color_format: String,
    active_tool: ToolKind,
    style: ToolStyle,
    annotations: AnnotationDoc,
    draft_item: Option<AnnotationItem>,
    text_draft: Option<TextDraft>,
    toolbar_buttons: Vec<ToolbarButton>,
    toolbar_rect: RectI,
    subbar_controls: Vec<SubBarControl>,
    subbar_rect: RectI,
    hovered_tooltip: Option<String>,
    // History navigation
    history_view_idx: Option<usize>,
    on_finish: Option<Box<dyn FnOnce(SnipOutcome)>>,
}

thread_local! {
    static ACTIVE_SNIP: RefCell<Option<SnipState>> = const { RefCell::new(None) };
    static SNIP_HISTORY: RefCell<Vec<SnipHistoryEntry>> = const { RefCell::new(Vec::new()) };
    static SNIP_CLASS_REGISTERED: RefCell<bool> = const { RefCell::new(false) };
}

pub fn is_snip_active() -> bool {
    ACTIVE_SNIP.with(|s| s.borrow().is_some())
}

pub fn last_snip_region() -> Option<RectI> {
    SNIP_HISTORY.with(|h| h.borrow().last().map(|e| e.selection))
}

pub fn start_snip(
    config: AppConfig,
    instant_copy_mode: bool,
    preset_selection: Option<RectI>,
    on_finish: Box<dyn FnOnce(SnipOutcome)>,
) -> Result<(), String> {
    if is_snip_active() {
        return Ok(());
    }
    crate::hotkeys::set_snip_active(true);

    let screen = match capture_screen(config.snip.capture_cursor) {
        Ok(s) => s,
        Err(e) => {
            crate::hotkeys::set_snip_active(false);
            return Err(e);
        }
    };
    let Some(base_pixmap) = screen.image.to_pixmap() else {
        crate::hotkeys::set_snip_active(false);
        return Err("Failed to build base pixmap".to_string());
    };
    let dimmed_pixmap = build_dimmed_pixmap(&base_pixmap, config.snip.mask_opacity);

    let mut cursor_pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut cursor_pt);
    }
    let mx = (cursor_pt.x - screen.virtual_x).clamp(0, screen.width as i32 - 1);
    let my = (cursor_pt.y - screen.virtual_y).clamp(0, screen.height as i32 - 1);

    let detector = UiElementDetector::new();
    // Use fast DWM window/monitor detection immediately so F1 opens instantaneously (<30ms);
    // UIA sub-elements kick in smoothly on mouse move without blocking startup!
    let mut detect_candidates = Vec::new();
    if config.snip.auto_detect_windows {
        for &w in &screen.windows {
            if w.contains(mx, my) {
                detect_candidates.push(w);
                break;
            }
        }
    }
    for &m in &screen.monitors {
        if m.contains(mx, my) && !detect_candidates.contains(&m) {
            detect_candidates.push(m);
        }
    }

    let (selection, selection_confirmed) = if let Some(sel) = preset_selection {
        let bounds = RectI {
            x: 0,
            y: 0,
            w: screen.width as i32,
            h: screen.height as i32,
        };
        let clamped = sel.clamp_to(bounds);
        if clamped.w > 4 && clamped.h > 4 {
            (Some(clamped), true)
        } else {
            (None, false)
        }
    } else {
        (None, false)
    };

    let color_format = config.snip.color_format.clone();
    let vx = screen.virtual_x;
    let vy = screen.virtual_y;
    let vw = screen.width as i32;
    let vh = screen.height as i32;

    ensure_snip_window_class();

    let cls = to_wide("OpenSnipasteOverlay");
    let title = to_wide("OpenSnipaste Snip");
    let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };

    let hwnd = match unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            PCWSTR(cls.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_POPUP | WS_VISIBLE,
            vx,
            vy,
            vw,
            vh,
            None,
            None,
            hinst,
            None,
        )
    } {
        Ok(h) => h,
        Err(e) => {
            crate::hotkeys::set_snip_active(false);
            return Err(format!("Failed to create snip overlay window: {}", e));
        }
    };

    let mut state = SnipState {
        hwnd,
        config,
        instant_copy_mode,
        screen,
        base_pixmap,
        dimmed_pixmap,
        detector,
        detect_candidates,
        detect_depth: 0,
        selection,
        selection_confirmed,
        drag: DragMode::None,
        mouse_x: mx,
        mouse_y: my,
        color_format,
        active_tool: ToolKind::None,
        style: ToolStyle::default(),
        annotations: AnnotationDoc::default(),
        draft_item: None,
        text_draft: None,
        toolbar_buttons: Vec::new(),
        toolbar_rect: RectI::default(),
        subbar_controls: Vec::new(),
        subbar_rect: RectI::default(),
        hovered_tooltip: None,
        history_view_idx: None,
        on_finish: Some(on_finish),
    };
    state.rebuild_toolbar_layout();

    ACTIVE_SNIP.with(|slot| {
        *slot.borrow_mut() = Some(state);
    });

    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(hwnd);
        let _ = InvalidateRect(hwnd, None, false);
    }

    Ok(())
}

fn ensure_snip_window_class() {
    SNIP_CLASS_REGISTERED.with(|reg| {
        if *reg.borrow() {
            return;
        }
        let cls = to_wide("OpenSnipasteOverlay");
        let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };
        let wc = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(snip_wnd_proc),
            hInstance: hinst.into(),
            hCursor: unsafe { LoadCursorW(None, IDC_CROSS).unwrap_or_default() },
            lpszClassName: PCWSTR(cls.as_ptr()),
            ..Default::default()
        };
        unsafe {
            RegisterClassW(&wc);
        }
        *reg.borrow_mut() = true;
    });
}

fn build_dimmed_pixmap(base: &Pixmap, opacity: u8) -> Pixmap {
    let mut dimmed = base.clone();
    let keep = (255u16 - opacity as u16) as u32;
    for px in dimmed.data_mut().chunks_exact_mut(4) {
        px[0] = ((px[0] as u32 * keep) / 255) as u8;
        px[1] = ((px[1] as u32 * keep) / 255) as u8;
        px[2] = ((px[2] as u32 * keep) / 255) as u8;
        px[3] = 255;
    }
    dimmed
}

fn is_key_down(vk: u16) -> bool {
    unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

impl SnipState {
    fn screen_bounds(&self) -> RectI {
        RectI {
            x: 0,
            y: 0,
            w: self.screen.width as i32,
            h: self.screen.height as i32,
        }
    }

    fn current_hover_rect(&self) -> Option<RectI> {
        if self.detect_candidates.is_empty() {
            return None;
        }
        let idx = self.detect_depth.min(self.detect_candidates.len() - 1);
        Some(self.detect_candidates[idx])
    }

    fn commit_text_draft(&mut self) {
        if let Some(td) = self.text_draft.take() {
            if !td.text.trim().is_empty() {
                self.annotations.push(AnnotationItem::Text {
                    x: td.x,
                    y: td.y,
                    text: td.text,
                    color: self.style.color,
                    font_size: self.style.font_size,
                    bold: self.style.bold,
                });
            }
        }
    }

    fn handle_rects(sel: RectI) -> [RectI; 8] {
        let hs = 8;
        let half = hs / 2;
        let x0 = sel.x;
        let xm = sel.x + sel.w / 2;
        let x1 = sel.right();
        let y0 = sel.y;
        let ym = sel.y + sel.h / 2;
        let y1 = sel.bottom();
        [
            RectI { x: x0 - half, y: y0 - half, w: hs, h: hs }, // 0 TL
            RectI { x: xm - half, y: y0 - half, w: hs, h: hs }, // 1 T
            RectI { x: x1 - half, y: y0 - half, w: hs, h: hs }, // 2 TR
            RectI { x: x1 - half, y: ym - half, w: hs, h: hs }, // 3 R
            RectI { x: x1 - half, y: y1 - half, w: hs, h: hs }, // 4 BR
            RectI { x: xm - half, y: y1 - half, w: hs, h: hs }, // 5 B
            RectI { x: x0 - half, y: y1 - half, w: hs, h: hs }, // 6 BL
            RectI { x: x0 - half, y: ym - half, w: hs, h: hs }, // 7 L
        ]
    }

    fn hit_handle(&self, mx: i32, my: i32) -> Option<usize> {
        let sel = self.selection?;
        for (i, h) in Self::handle_rects(sel).iter().enumerate() {
            let expanded = RectI {
                x: h.x - 3,
                y: h.y - 3,
                w: h.w + 6,
                h: h.h + 6,
            };
            if expanded.contains(mx, my) {
                return Some(i);
            }
        }
        None
    }

    fn rebuild_toolbar_layout(&mut self) {
        self.toolbar_buttons.clear();
        self.subbar_controls.clear();
        self.toolbar_rect = RectI::default();
        self.subbar_rect = RectI::default();

        let Some(sel) = self.selection else {
            return;
        };
        if !self.selection_confirmed || sel.w < 2 || sel.h < 2 {
            return;
        }

        let specs: &[(ToolbarAction, &str, &str)] = &[
            (ToolbarAction::Tool(ToolKind::Rect), "矩形 (1)", "Rectangle (1)"),
            (ToolbarAction::Tool(ToolKind::Ellipse), "椭圆 (2)", "Ellipse (2)"),
            (ToolbarAction::Tool(ToolKind::Line), "直线 (3)", "Line (3)"),
            (ToolbarAction::Tool(ToolKind::Arrow), "箭头 (4)", "Arrow (4)"),
            (ToolbarAction::Tool(ToolKind::Pencil), "画笔 (5)", "Pencil (5)"),
            (ToolbarAction::Tool(ToolKind::Marker), "记号笔 (6)", "Marker (6)"),
            (ToolbarAction::Tool(ToolKind::Mosaic), "马赛克 (7)", "Mosaic (7)"),
            (ToolbarAction::Tool(ToolKind::Blur), "高斯模糊 (8)", "Gaussian Blur (8)"),
            (ToolbarAction::Tool(ToolKind::Text), "文字 (T)", "Text (T)"),
            (ToolbarAction::Tool(ToolKind::StepNumber), "序号 (N)", "Step Badge (N)"),
            (ToolbarAction::Tool(ToolKind::Eraser), "橡皮擦 (E)", "Eraser (E)"),
            (ToolbarAction::Undo, "撤销 (Ctrl+Z)", "Undo (Ctrl+Z)"),
            (ToolbarAction::Redo, "重做 (Ctrl+Y)", "Redo (Ctrl+Y)"),
            (ToolbarAction::Save, "另存为 (Ctrl+S)", "Save As (Ctrl+S)"),
            (ToolbarAction::QuickSave, "快速保存 (Ctrl+Shift+S)", "Quick Save (Ctrl+Shift+S)"),
            (ToolbarAction::Pin, "贴到屏幕 (Ctrl+T / F3)", "Pin to Screen (Ctrl+T)"),
            (ToolbarAction::Ocr, "图片转文字 OCR (O)", "Image to Text / OCR (O)"),
            (ToolbarAction::Cancel, "取消 (Esc)", "Cancel (Esc)"),
            (ToolbarAction::Copy, "复制到剪贴板 (Enter)", "Copy (Enter)"),
        ];

        let btn_w = 32;
        let btn_h = 30;
        let gap = 2;
        let pad = 6;
        let sep_extra = 8; // visual divider gaps after Eraser and Redo
        let total_w = pad * 2 + (specs.len() as i32) * (btn_w + gap) - gap + sep_extra * 2;
        let total_h = btn_h + pad * 2;

        let bounds = self.screen_bounds();
        let mut tx = sel.right() - total_w;
        if tx < bounds.x + 8 {
            tx = sel.x.max(bounds.x + 8);
        }
        if tx + total_w > bounds.right() - 8 {
            tx = (bounds.right() - 8 - total_w).max(bounds.x + 8);
        }

        let show_subbar = self.active_tool != ToolKind::None;
        let sub_h = if show_subbar { 38 } else { 0 };
        let needed_h = total_h + if show_subbar { sub_h + 6 } else { 0 };

        let mut ty = sel.bottom() + 8;
        if ty + needed_h > bounds.bottom() - 8 {
            ty = sel.y - needed_h - 8;
            if ty < bounds.y + 8 {
                ty = (sel.bottom() - needed_h - 8).max(bounds.y + 8);
            }
        }

        self.toolbar_rect = RectI {
            x: tx,
            y: ty,
            w: total_w,
            h: total_h,
        };

        let mut cx = tx + pad;
        for (i, &(action, zh, en)) in specs.iter().enumerate() {
            if i == 11 || i == 13 {
                cx += sep_extra;
            }
            self.toolbar_buttons.push(ToolbarButton {
                rect: RectI {
                    x: cx,
                    y: ty + pad,
                    w: btn_w,
                    h: btn_h,
                },
                action,
                tooltip_zh: zh,
                tooltip_en: en,
            });
            cx += btn_w + gap;
        }

        // Secondary style bar
        if show_subbar {
            let sub_y = ty + total_h + 5;
            let mut sx = tx + 8;
            let sy = sub_y + 7;

            // Thickness/size presets
            for &val in &[2.0f32, 4.0, 8.0] {
                self.subbar_controls.push(SubBarControl {
                    rect: RectI {
                        x: sx,
                        y: sy,
                        w: 24,
                        h: 24,
                    },
                    kind: SubControlKind::Thickness(val),
                });
                sx += 28;
            }
            sx += 6;

            // Mode toggle button (Hollow/Fill, Brush/Rect, Bold)
            if matches!(self.active_tool, ToolKind::Rect | ToolKind::Ellipse) {
                self.subbar_controls.push(SubBarControl {
                    rect: RectI { x: sx, y: sy, w: 46, h: 24 },
                    kind: SubControlKind::ToggleFilled,
                });
                sx += 54;
            } else if matches!(self.active_tool, ToolKind::Mosaic | ToolKind::Blur) {
                self.subbar_controls.push(SubBarControl {
                    rect: RectI { x: sx, y: sy, w: 54, h: 24 },
                    kind: SubControlKind::TogglePrivacyMode,
                });
                sx += 62;
            } else if self.active_tool == ToolKind::Text {
                self.subbar_controls.push(SubBarControl {
                    rect: RectI { x: sx, y: sy, w: 32, h: 24 },
                    kind: SubControlKind::ToggleBold,
                });
                sx += 40;
            }

            // Color swatches (except Mosaic/Blur/Eraser)
            if !matches!(
                self.active_tool,
                ToolKind::Mosaic | ToolKind::Blur | ToolKind::Eraser
            ) {
                for &col in PALETTE_COLORS {
                    self.subbar_controls.push(SubBarControl {
                        rect: RectI {
                            x: sx,
                            y: sy + 2,
                            w: 20,
                            h: 20,
                        },
                        kind: SubControlKind::Color(col),
                    });
                    sx += 24;
                }
            }

            let sub_w = (sx - tx + 6).max(160);
            self.subbar_rect = RectI {
                x: tx,
                y: sub_y,
                w: sub_w,
                h: sub_h,
            };
        }
    }

    fn export_final_image(&mut self) -> Option<(RgbaImage, RectI)> {
        self.commit_text_draft();
        let sel = self.selection?;
        if sel.w <= 0 || sel.h <= 0 {
            return None;
        }
        let cropped = self.screen.image.crop(sel.x, sel.y, sel.w, sel.h);
        let mut pm = cropped.to_pixmap()?;
        let clean = pm.clone();
        self.annotations
            .render_all(&mut pm, sel.x as f32, sel.y as f32, Some(&clean), None);
        Some((RgbaImage::from_pixmap(&pm), sel))
    }

    fn push_history(&self) {
        if let Some(sel) = self.selection {
            if sel.w > 2 && sel.h > 2 {
                let entry = SnipHistoryEntry {
                    screen: self.screen.clone(),
                    selection: sel,
                    annotations: self.annotations.clone(),
                };
                let max_h = self.config.general.max_snip_history.max(1);
                SNIP_HISTORY.with(|hist| {
                    let mut h = hist.borrow_mut();
                    h.push(entry);
                    while h.len() > max_h {
                        h.remove(0);
                    }
                });
            }
        }
    }

    fn load_history_delta(&mut self, delta: i32) {
        let len = SNIP_HISTORY.with(|h| h.borrow().len());
        if len == 0 {
            return;
        }
        let next_idx = match self.history_view_idx {
            None => {
                if delta < 0 {
                    len - 1
                } else {
                    return;
                }
            }
            Some(cur) => {
                let n = cur as i32 + delta;
                if n < 0 {
                    0
                } else if n >= len as i32 {
                    len - 1
                } else {
                    n as usize
                }
            }
        };
        let entry = SNIP_HISTORY.with(|h| h.borrow().get(next_idx).cloned());
        if let Some(e) = entry {
            if let Some(bp) = e.screen.image.to_pixmap() {
                self.screen = e.screen;
                self.dimmed_pixmap = build_dimmed_pixmap(&bp, self.config.snip.mask_opacity);
                self.base_pixmap = bp;
                self.selection = Some(e.selection);
                self.selection_confirmed = true;
                self.annotations = e.annotations;
                self.history_view_idx = Some(next_idx);
                self.rebuild_toolbar_layout();
                self.invalidate();
            }
        }
    }

    fn render_frame(&self) -> Pixmap {
        let mut pm = self.dimmed_pixmap.clone();
        let active_sel = self.selection.or_else(|| self.current_hover_rect());

        if let Some(sel) = active_sel {
            if sel.w > 0 && sel.h > 0 {
                // Copy crisp undimmed pixels inside selection
                let pw = pm.width() as i32;
                let ph = pm.height() as i32;
                let x0 = sel.x.clamp(0, pw);
                let y0 = sel.y.clamp(0, ph);
                let x1 = sel.right().clamp(0, pw);
                let y1 = sel.bottom().clamp(0, ph);
                if x1 > x0 && y1 > y0 {
                    let row_bytes = ((x1 - x0) * 4) as usize;
                    let src = self.base_pixmap.data();
                    let dst = pm.data_mut();
                    for row in y0..y1 {
                        let off = ((row * pw + x0) * 4) as usize;
                        dst[off..off + row_bytes].copy_from_slice(&src[off..off + row_bytes]);
                    }
                }

                // Render annotations clipped to selection!
                if self.selection.is_some()
                    && (!self.annotations.items.is_empty()
                        || self.draft_item.is_some()
                        || self.text_draft.is_some())
                {
                    let cropped_img = self.screen.image.crop(sel.x, sel.y, sel.w, sel.h);
                    if let Some(mut sub) = cropped_img.to_pixmap() {
                        let clean = sub.clone();
                        self.annotations.render_all(
                            &mut sub,
                            sel.x as f32,
                            sel.y as f32,
                            Some(&clean),
                            self.draft_item.as_ref(),
                        );
                        if let Some(td) = &self.text_draft {
                            let preview = format!("{}|", td.text);
                            let (tw, th) = measure_text(&preview, self.style.font_size, self.style.bold, false);
                            fill_rounded_rect(
                                &mut sub,
                                td.x - sel.x as f32 - 4.0,
                                td.y - sel.y as f32 - 2.0,
                                tw.max(40.0) + 12.0,
                                th.max(self.style.font_size * 1.35) + 6.0,
                                3.0,
                                [0, 0, 0, 95],
                            );
                            stroke_rect(
                                &mut sub,
                                td.x - sel.x as f32 - 4.0,
                                td.y - sel.y as f32 - 2.0,
                                tw.max(40.0) + 12.0,
                                th.max(self.style.font_size * 1.35) + 6.0,
                                [32, 160, 255, 230],
                                1.5,
                            );
                            draw_text(
                                &mut sub,
                                td.x - sel.x as f32,
                                td.y - sel.y as f32,
                                &preview,
                                self.style.font_size,
                                [self.style.color[0], self.style.color[1], self.style.color[2], 255],
                                self.style.bold,
                                false,
                                true,
                            );
                        }
                        pm.draw_pixmap(
                            sel.x,
                            sel.y,
                            sub.as_ref(),
                            &tiny_skia::PixmapPaint::default(),
                            Transform::identity(),
                            None,
                        );
                    }
                }

                // Draw Snipaste selection border
                let bc = self.config.snip.border_color;
                let bw = self.config.snip.border_width.max(1.0);
                stroke_rect(
                    &mut pm,
                    sel.x as f32 - 0.5,
                    sel.y as f32 - 0.5,
                    sel.w as f32 + 1.0,
                    sel.h as f32 + 1.0,
                    [bc[0], bc[1], bc[2], 255],
                    bw,
                );

                // Draw 8 resize handles when selection exists
                if self.selection.is_some() {
                    for h in Self::handle_rects(sel) {
                        fill_rect(&mut pm, h.x as f32, h.y as f32, h.w as f32, h.h as f32, [255, 255, 255, 255]);
                        stroke_rect(
                            &mut pm,
                            h.x as f32,
                            h.y as f32,
                            h.w as f32,
                            h.h as f32,
                            [bc[0], bc[1], bc[2], 255],
                            1.5,
                        );
                    }
                }

                // Size badge above top-left corner of selection
                if self.config.snip.show_size_info {
                    let info = if let Some(hidx) = self.history_view_idx {
                        format!("{} × {}  [历史 #{}]", sel.w, sel.h, hidx + 1)
                    } else {
                        format!("{} × {}", sel.w, sel.h)
                    };
                    let (tw, _th) = measure_text(&info, 13.0, false, true);
                    let badge_w = tw + 16.0;
                    let badge_h = 24.0;
                    let bx = (sel.x as f32).clamp(6.0, (self.screen.width as f32 - badge_w - 6.0).max(6.0));
                    let mut by = sel.y as f32 - badge_h - 6.0;
                    if by < 6.0 {
                        by = sel.y as f32 + 6.0;
                    }
                    fill_rounded_rect(&mut pm, bx, by, badge_w, badge_h, 4.0, [24, 26, 30, 215]);
                    draw_text(&mut pm, bx + 8.0, by + 4.0, &info, 13.0, [245, 247, 250, 255], false, true, false);
                }
            }
        }

        // Draw Floating Toolbar & Style Sub-bar
        if self.selection_confirmed && self.toolbar_rect.w > 0 {
            self.draw_toolbar(&mut pm);
        }

        // Draw Magnifier & Color Picker HUD (before confirmation, while resizing/creating, or holding Alt)
        let show_mag = self.config.snip.show_magnifier
            && (!self.selection_confirmed
                || matches!(
                    self.drag,
                    DragMode::CreatingSelection { .. } | DragMode::ResizingHandle { .. }
                )
                || is_key_down(VK_MENU.0));
        if show_mag {
            self.draw_magnifier(&mut pm);
        }

        // Draw hovered tooltip
        if let Some(tip) = &self.hovered_tooltip {
            let (tw, _) = measure_text(tip, 12.0, false, false);
            let bw = tw + 14.0;
            let bh = 24.0;
            let bx = (self.mouse_x as f32 + 12.0).clamp(4.0, (self.screen.width as f32 - bw - 4.0).max(4.0));
            let by = (self.toolbar_rect.y as f32 - bh - 6.0).max(6.0);
            fill_rounded_rect(&mut pm, bx, by, bw, bh, 4.0, [20, 22, 26, 235]);
            draw_text(&mut pm, bx + 7.0, by + 4.5, tip, 12.0, [245, 245, 248, 255], false, false, false);
        }

        pm
    }

    fn draw_magnifier(&self, pm: &mut Pixmap) {
        let grid_w = 15i32;
        let grid_h = 11i32;
        let cell = 9i32;
        let preview_w = grid_w * cell;
        let preview_h = grid_h * cell;
        let info_h = 56i32;
        let box_w = preview_w + 4;
        let box_h = preview_h + info_h + 4;

        let mut mx = self.mouse_x + 18;
        let mut my = self.mouse_y + 18;
        if mx + box_w > self.screen.width as i32 - 8 {
            mx = self.mouse_x - box_w - 18;
        }
        if my + box_h > self.screen.height as i32 - 8 {
            my = self.mouse_y - box_h - 18;
        }
        mx = mx.max(6);
        my = my.max(6);

        fill_rounded_rect(
            pm,
            mx as f32,
            my as f32,
            box_w as f32,
            box_h as f32,
            5.0,
            [24, 26, 30, 240],
        );

        let px0 = mx + 2;
        let py0 = my + 2;
        let half_gx = grid_w / 2;
        let half_gy = grid_h / 2;

        for gy in 0..grid_h {
            for gx in 0..grid_w {
                let sx = self.mouse_x + (gx - half_gx);
                let sy = self.mouse_y + (gy - half_gy);
                let c = self.screen.image.get_pixel(sx, sy);
                fill_rect(
                    pm,
                    (px0 + gx * cell) as f32,
                    (py0 + gy * cell) as f32,
                    cell as f32,
                    cell as f32,
                    [c[0], c[1], c[2], 255],
                );
            }
        }

        // Crosshair highlight lines
        let cx = px0 + half_gx * cell;
        let cy = py0 + half_gy * cell;
        let ac = self.config.snip.border_color;
        fill_rect(pm, px0 as f32, (cy + cell / 2) as f32, preview_w as f32, 1.0, [ac[0], ac[1], ac[2], 140]);
        fill_rect(pm, (cx + cell / 2) as f32, py0 as f32, 1.0, preview_h as f32, [ac[0], ac[1], ac[2], 140]);
        stroke_rect(pm, cx as f32, cy as f32, cell as f32, cell as f32, [255, 255, 255, 255], 1.5);

        let center = self.screen.image.get_pixel(self.mouse_x, self.mouse_y);
        let col_str = format_color(center[0], center[1], center[2], &self.color_format);
        let pos_str = format!(
            "({},{})",
            self.screen.virtual_x + self.mouse_x,
            self.screen.virtual_y + self.mouse_y
        );

        let info_y = (py0 + preview_h + 6) as f32;
        // Color swatch
        fill_rounded_rect(pm, (mx + 8) as f32, info_y + 2.0, 14.0, 14.0, 2.0, [center[0], center[1], center[2], 255]);
        stroke_rect(pm, (mx + 8) as f32, info_y + 2.0, 14.0, 14.0, [255, 255, 255, 200], 1.0);
        draw_text(pm, (mx + 27) as f32, info_y + 1.0, &col_str, 12.0, [240, 244, 248, 255], true, true, false);
        draw_text(pm, (mx + 8) as f32, info_y + 20.0, &pos_str, 11.5, [175, 185, 198, 255], false, true, false);
        let hint = if self.config.is_zh() { "C复制色值 Shift切换" } else { "C:Copy  Shift:Fmt" };
        draw_text(pm, (mx + 8) as f32, info_y + 36.0, hint, 10.5, [130, 145, 165, 255], false, false, false);

        stroke_rounded_rect(
            pm,
            mx as f32 + 0.5,
            my as f32 + 0.5,
            box_w as f32 - 1.0,
            box_h as f32 - 1.0,
            5.0,
            [90, 96, 110, 220],
            1.0,
        );
    }

    fn draw_toolbar(&self, pm: &mut Pixmap) {
        let tr = self.toolbar_rect;
        // Main bar background
        fill_rounded_rect(pm, tr.x as f32, tr.y as f32, tr.w as f32, tr.h as f32, 6.0, [30, 33, 38, 242]);
        stroke_rounded_rect(pm, tr.x as f32 + 0.5, tr.y as f32 + 0.5, tr.w as f32 - 1.0, tr.h as f32 - 1.0, 6.0, [75, 80, 92, 220], 1.0);

        let accent = self.config.general.theme_accent;

        for (i, btn) in self.toolbar_buttons.iter().enumerate() {
            if i == 11 || i == 13 {
                let div_x = (btn.rect.x - 5) as f32;
                draw_line(pm, div_x, (tr.y + 8) as f32, div_x, (tr.bottom() - 8) as f32, [80, 86, 98, 180], 1.0);
            }

            let is_active = match btn.action {
                ToolbarAction::Tool(tk) => tk == self.active_tool,
                _ => false,
            };
            let is_hover = btn.rect.contains(self.mouse_x, self.mouse_y);

            if is_active {
                fill_rounded_rect(
                    pm,
                    btn.rect.x as f32,
                    btn.rect.y as f32,
                    btn.rect.w as f32,
                    btn.rect.h as f32,
                    4.0,
                    [accent[0], accent[1], accent[2], 215],
                );
            } else if is_hover {
                fill_rounded_rect(
                    pm,
                    btn.rect.x as f32,
                    btn.rect.y as f32,
                    btn.rect.w as f32,
                    btn.rect.h as f32,
                    4.0,
                    [65, 70, 82, 220],
                );
            }

            draw_toolbar_icon(pm, btn.rect, btn.action, is_active);
        }

        // Draw Secondary Style Bar
        if self.subbar_rect.w > 0 {
            let sr = self.subbar_rect;
            fill_rounded_rect(pm, sr.x as f32, sr.y as f32, sr.w as f32, sr.h as f32, 6.0, [34, 37, 44, 240]);
            stroke_rounded_rect(pm, sr.x as f32 + 0.5, sr.y as f32 + 0.5, sr.w as f32 - 1.0, sr.h as f32 - 1.0, 6.0, [75, 80, 92, 210], 1.0);

            for ctrl in &self.subbar_controls {
                let r = ctrl.rect;
                match ctrl.kind {
                    SubControlKind::Thickness(val) => {
                        let active = if self.active_tool == ToolKind::Text {
                            (self.style.font_size - (val * 3.0 + 12.0)).abs() < 2.0
                        } else {
                            (self.style.stroke_width - val).abs() < 0.5
                        };
                        if active {
                            fill_rounded_rect(pm, r.x as f32, r.y as f32, r.w as f32, r.h as f32, 4.0, [accent[0], accent[1], accent[2], 190]);
                        }
                        let dot_r = (val * 0.75 + 1.5).clamp(2.5, 7.5);
                        fill_circle(pm, r.x as f32 + r.w as f32 * 0.5, r.y as f32 + r.h as f32 * 0.5, dot_r, [240, 242, 245, 255]);
                    }
                    SubControlKind::ToggleFilled => {
                        fill_rounded_rect(
                            pm,
                            r.x as f32,
                            r.y as f32,
                            r.w as f32,
                            r.h as f32,
                            4.0,
                            if self.style.filled { [accent[0], accent[1], accent[2], 210] } else { [55, 60, 70, 220] },
                        );
                        let lbl = if self.style.filled { "实心" } else { "空心" };
                        draw_text(pm, r.x as f32 + 9.0, r.y as f32 + 5.0, lbl, 12.0, [245, 245, 248, 255], false, false, false);
                    }
                    SubControlKind::TogglePrivacyMode => {
                        fill_rounded_rect(pm, r.x as f32, r.y as f32, r.w as f32, r.h as f32, 4.0, [55, 60, 70, 220]);
                        let lbl = if self.style.privacy_brush_mode { "画笔" } else { "矩形" };
                        draw_text(pm, r.x as f32 + 12.0, r.y as f32 + 5.0, lbl, 12.0, [245, 245, 248, 255], false, false, false);
                    }
                    SubControlKind::ToggleBold => {
                        fill_rounded_rect(
                            pm,
                            r.x as f32,
                            r.y as f32,
                            r.w as f32,
                            r.h as f32,
                            4.0,
                            if self.style.bold { [accent[0], accent[1], accent[2], 210] } else { [55, 60, 70, 220] },
                        );
                        draw_text(pm, r.x as f32 + 11.0, r.y as f32 + 4.0, "B", 14.0, [255, 255, 255, 255], true, false, false);
                    }
                    SubControlKind::Color(c) => {
                        let active = self.style.color == c;
                        fill_rounded_rect(pm, r.x as f32, r.y as f32, r.w as f32, r.h as f32, 3.0, [c[0], c[1], c[2], 255]);
                        if active {
                            stroke_rounded_rect(pm, r.x as f32 - 1.5, r.y as f32 - 1.5, r.w as f32 + 3.0, r.h as f32 + 3.0, 4.0, [255, 255, 255, 255], 2.0);
                        } else {
                            stroke_rounded_rect(pm, r.x as f32, r.y as f32, r.w as f32, r.h as f32, 3.0, [140, 145, 155, 160], 1.0);
                        }
                    }
                }
            }
        }
    }

    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(self.hwnd, None, false);
        }
    }
}

fn draw_toolbar_icon(pm: &mut Pixmap, r: RectI, action: ToolbarAction, active: bool) {
    let fg = if active { [255, 255, 255, 255] } else { [228, 232, 238, 255] };
    let cx = r.x as f32 + r.w as f32 * 0.5;
    let cy = r.y as f32 + r.h as f32 * 0.5;
    match action {
        ToolbarAction::Tool(ToolKind::Rect) => {
            stroke_rect(pm, cx - 7.5, cy - 5.5, 15.0, 11.0, fg, 1.8);
        }
        ToolbarAction::Tool(ToolKind::Ellipse) => {
            stroke_circle(pm, cx, cy, 6.5, fg, 1.8);
        }
        ToolbarAction::Tool(ToolKind::Line) => {
            draw_line(pm, cx - 7.0, cy + 6.0, cx + 7.0, cy - 6.0, fg, 2.0);
        }
        ToolbarAction::Tool(ToolKind::Arrow) => {
            draw_snipaste_arrow(pm, cx - 7.0, cy + 6.0, cx + 7.5, cy - 6.5, fg, 2.2);
        }
        ToolbarAction::Tool(ToolKind::Pencil) => {
            draw_line(pm, cx - 6.5, cy + 5.5, cx + 5.5, cy - 6.5, fg, 2.2);
            fill_circle(pm, cx - 6.5, cy + 5.5, 1.6, fg);
        }
        ToolbarAction::Tool(ToolKind::Marker) => {
            draw_line(pm, cx - 6.0, cy + 4.0, cx + 6.0, cy - 4.0, [255, 220, 60, 235], 5.5);
        }
        ToolbarAction::Tool(ToolKind::Mosaic) => {
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let bright = (dx + dy) % 2 == 0;
                    let col = if bright { fg } else { [120, 128, 140, 220] };
                    fill_rect(pm, cx + (dx as f32) * 4.5 - 2.0, cy + (dy as f32) * 4.5 - 2.0, 4.0, 4.0, col);
                }
            }
        }
        ToolbarAction::Tool(ToolKind::Blur) => {
            fill_circle(pm, cx, cy, 7.0, [fg[0], fg[1], fg[2], 70]);
            fill_circle(pm, cx, cy, 4.5, [fg[0], fg[1], fg[2], 140]);
            fill_circle(pm, cx, cy, 2.2, fg);
        }
        ToolbarAction::Tool(ToolKind::Text) => {
            draw_text(pm, cx - 4.5, cy - 8.5, "A", 16.0, fg, true, false, false);
        }
        ToolbarAction::Tool(ToolKind::StepNumber) => {
            fill_circle(pm, cx, cy, 7.5, [242, 72, 72, 255]);
            draw_text(pm, cx - 3.5, cy - 6.5, "1", 11.5, [255, 255, 255, 255], true, false, false);
        }
        ToolbarAction::Tool(ToolKind::Eraser) => {
            stroke_rounded_rect(pm, cx - 7.0, cy - 4.5, 14.0, 9.0, 2.0, fg, 1.6);
            fill_rect(pm, cx, cy - 4.0, 6.5, 8.0, [fg[0], fg[1], fg[2], 160]);
        }
        ToolbarAction::Undo => {
            draw_line(pm, cx - 5.0, cy - 1.0, cx + 6.0, cy - 1.0, fg, 1.8);
            draw_line(pm, cx - 5.0, cy - 1.0, cx - 1.0, cy - 5.0, fg, 1.8);
            draw_line(pm, cx - 5.0, cy - 1.0, cx - 1.0, cy + 3.0, fg, 1.8);
            draw_line(pm, cx + 6.0, cy - 1.0, cx + 6.0, cy + 5.0, fg, 1.8);
        }
        ToolbarAction::Redo => {
            draw_line(pm, cx + 5.0, cy - 1.0, cx - 6.0, cy - 1.0, fg, 1.8);
            draw_line(pm, cx + 5.0, cy - 1.0, cx + 1.0, cy - 5.0, fg, 1.8);
            draw_line(pm, cx + 5.0, cy - 1.0, cx + 1.0, cy + 3.0, fg, 1.8);
            draw_line(pm, cx - 6.0, cy - 1.0, cx - 6.0, cy + 5.0, fg, 1.8);
        }
        ToolbarAction::Save => {
            stroke_rounded_rect(pm, cx - 6.5, cy - 6.5, 13.0, 13.0, 1.5, fg, 1.6);
            fill_rect(pm, cx - 3.5, cy - 6.0, 7.0, 4.5, fg);
            fill_rect(pm, cx - 4.0, cy + 1.5, 8.0, 4.5, [fg[0], fg[1], fg[2], 160]);
        }
        ToolbarAction::QuickSave => {
            draw_line(pm, cx, cy - 6.5, cx, cy + 3.5, [90, 210, 255, 255], 2.0);
            draw_line(pm, cx - 4.5, cy - 0.5, cx, cy + 4.0, [90, 210, 255, 255], 2.0);
            draw_line(pm, cx + 4.5, cy - 0.5, cx, cy + 4.0, [90, 210, 255, 255], 2.0);
            draw_line(pm, cx - 6.5, cy + 6.5, cx + 6.5, cy + 6.5, [90, 210, 255, 255], 2.0);
        }
        ToolbarAction::Pin => {
            let gold = [255, 200, 60, 255];
            fill_circle(pm, cx, cy - 3.5, 4.5, gold);
            draw_line(pm, cx, cy + 1.0, cx, cy + 8.0, gold, 2.2);
        }
        ToolbarAction::Ocr => {
            let cyan = [64, 212, 255, 255];
            stroke_rounded_rect(pm, cx - 8.0, cy - 7.5, 16.0, 15.0, 2.5, cyan, 1.4);
            draw_text(pm, cx - 5.5, cy - 6.8, "文", 11.5, [255, 255, 255, 255], true, false, false);
        }
        ToolbarAction::Cancel => {
            let red = [255, 95, 95, 255];
            draw_line(pm, cx - 5.5, cy - 5.5, cx + 5.5, cy + 5.5, red, 2.2);
            draw_line(pm, cx + 5.5, cy - 5.5, cx - 5.5, cy + 5.5, red, 2.2);
        }
        ToolbarAction::Copy => {
            let green = [72, 224, 128, 255];
            draw_line(pm, cx - 6.5, cy + 0.5, cx - 1.5, cy + 5.5, green, 2.4);
            draw_line(pm, cx - 1.5, cy + 5.5, cx + 7.5, cy - 5.0, green, 2.4);
        }
        ToolbarAction::Tool(ToolKind::None) => {}
    }
}

fn finish_snip(outcome: SnipOutcome) {
    crate::hotkeys::set_snip_active(false);
    let taken = ACTIVE_SNIP.with(|slot| slot.borrow_mut().take());
    if let Some(mut state) = taken {
        unsafe {
            let _ = ReleaseCapture();
            let _ = DestroyWindow(state.hwnd);
        }
        if let Some(cb) = state.on_finish.take() {
            cb(outcome);
        }
    }
}

fn trigger_copy_action() {
    let result = ACTIVE_SNIP.with(|slot| {
        let mut guard = slot.borrow_mut();
        let state = guard.as_mut()?;
        state.push_history();
        let (img, _sel) = state.export_final_image()?;
        let _ = copy_image_to_clipboard(&img);
        let saved = if state.config.output.auto_save_on_copy {
            let p = state.config.quick_save_path();
            if img.save_to_path(&p, state.config.output.jpeg_quality).is_ok() {
                Some(p)
            } else {
                None
            }
        } else {
            None
        };
        Some(SnipOutcome::Copied {
            image: img,
            saved_path: saved,
        })
    });
    if let Some(out) = result {
        finish_snip(out);
    }
}

fn trigger_pin_action() {
    let result = ACTIVE_SNIP.with(|slot| {
        let mut guard = slot.borrow_mut();
        let state = guard.as_mut()?;
        state.push_history();
        let (img, sel) = state.export_final_image()?;
        Some(SnipOutcome::Pinned {
            image: img,
            screen_x: state.screen.virtual_x + sel.x,
            screen_y: state.screen.virtual_y + sel.y,
        })
    });
    if let Some(out) = result {
        finish_snip(out);
    }
}

fn trigger_ocr_action() {
    let result = ACTIVE_SNIP.with(|slot| {
        let mut guard = slot.borrow_mut();
        let state = guard.as_mut()?;
        state.push_history();
        let (img, _sel) = state.export_final_image()?;
        Some(SnipOutcome::Ocr { image: img })
    });
    if let Some(out) = result {
        finish_snip(out);
    }
}

fn trigger_quick_save_action() {
    let result = ACTIVE_SNIP.with(|slot| {
        let mut guard = slot.borrow_mut();
        let state = guard.as_mut()?;
        state.push_history();
        let (img, _sel) = state.export_final_image()?;
        let path = state.config.quick_save_path();
        if img
            .save_to_path(&path, state.config.output.jpeg_quality)
            .is_ok()
        {
            if state.config.output.auto_copy_on_save {
                let _ = copy_image_to_clipboard(&img);
            }
            Some(SnipOutcome::Saved { path, image: img })
        } else {
            None
        }
    });
    if let Some(out) = result {
        finish_snip(out);
    }
}

fn trigger_save_as_action() {
    let exported = ACTIVE_SNIP.with(|slot| {
        let mut guard = slot.borrow_mut();
        let state = guard.as_mut()?;
        let (img, _sel) = state.export_final_image()?;
        Some((
            state.hwnd,
            img,
            state.config.clone(),
        ))
    });
    let Some((hwnd, img, cfg)) = exported else {
        return;
    };

    if let Some(path) = open_save_image_dialog(hwnd, &cfg) {
        if img.save_to_path(&path, cfg.output.jpeg_quality).is_ok() {
            ACTIVE_SNIP.with(|slot| {
                if let Some(s) = slot.borrow().as_ref() {
                    s.push_history();
                }
            });
            if cfg.output.auto_copy_on_save {
                let _ = copy_image_to_clipboard(&img);
            }
            finish_snip(SnipOutcome::Saved { path, image: img });
        }
    }
}

pub fn open_save_image_dialog(owner: HWND, cfg: &AppConfig) -> Option<PathBuf> {
    let default_name = format!(
        "{}.{}",
        chrono::Local::now().format(&cfg.output.quick_save_pattern),
        cfg.output.default_format
    );
    let mut file_buf = vec![0u16; 1024];
    for (i, ch) in default_name.encode_utf16().take(file_buf.len() - 1).enumerate() {
        file_buf[i] = ch;
    }
    let filter: Vec<u16> = "PNG Image (*.png)\0*.png\0JPEG Image (*.jpg)\0*.jpg;*.jpeg\0WebP Image (*.webp)\0*.webp\0BMP Image (*.bmp)\0*.bmp\0\0"
        .encode_utf16()
        .collect();
    let def_ext = to_wide("png");
    let init_dir = to_wide(&cfg.output.quick_save_dir);

    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        nFilterIndex: 1,
        lpstrFile: windows::core::PWSTR(file_buf.as_mut_ptr()),
        nMaxFile: file_buf.len() as u32,
        lpstrInitialDir: PCWSTR(init_dir.as_ptr()),
        lpstrDefExt: PCWSTR(def_ext.as_ptr()),
        Flags: OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST,
        ..Default::default()
    };

    unsafe {
        if GetSaveFileNameW(&mut ofn).as_bool() {
            let len = file_buf.iter().position(|&c| c == 0).unwrap_or(file_buf.len());
            let s = String::from_utf16_lossy(&file_buf[..len]);
            if !s.is_empty() {
                return Some(PathBuf::from(s));
            }
        }
    }
    None
}

unsafe extern "system" fn snip_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        0x0053 => return LRESULT(1), // WM_HELP: never open Windows Help webpage on F1
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            ACTIVE_SNIP.with(|slot| {
                if let Ok(guard) = slot.try_borrow() {
                    if let Some(state) = guard.as_ref() {
                        let frame = state.render_frame();
                        blit_pixmap_to_hdc(hdc, 0, 0, &frame);
                    }
                }
            });
            let _ = EndPaint(hwnd, &ps);
            return LRESULT(0);
        }
        WM_SETCURSOR => {
            let cursor_id = ACTIVE_SNIP.with(|slot| {
                let Ok(guard) = slot.try_borrow() else {
                    return IDC_CROSS;
                };
                let Some(state) = guard.as_ref() else {
                    return IDC_CROSS;
                };
                if state.toolbar_rect.contains(state.mouse_x, state.mouse_y)
                    || state.subbar_rect.contains(state.mouse_x, state.mouse_y)
                {
                    return IDC_ARROW;
                }
                if let Some(h) = state.hit_handle(state.mouse_x, state.mouse_y) {
                    return match h {
                        0 | 4 => IDC_SIZENWSE,
                        2 | 6 => IDC_SIZENESW,
                        1 | 5 => IDC_SIZENS,
                        _ => IDC_SIZEWE,
                    };
                }
                if state.selection_confirmed {
                    if let Some(sel) = state.selection {
                        if sel.contains(state.mouse_x, state.mouse_y) {
                            return match state.active_tool {
                                ToolKind::None => IDC_SIZEALL,
                                ToolKind::Text => IDC_IBEAM,
                                _ => IDC_CROSS,
                            };
                        }
                    }
                }
                IDC_CROSS
            });
            if let Ok(cur) = LoadCursorW(None, cursor_id) {
                SetCursor(cur);
            }
            return LRESULT(1);
        }
        WM_MOUSEMOVE => {
            let mx = (lparam.0 & 0xFFFF) as i16 as i32;
            let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            ACTIVE_SNIP.with(|slot| {
                let Ok(mut guard) = slot.try_borrow_mut() else {
                    return;
                };
                let Some(state) = guard.as_mut() else {
                    return;
                };
                state.mouse_x = mx;
                state.mouse_y = my;

                // Update tooltip
                state.hovered_tooltip = None;
                for btn in &state.toolbar_buttons {
                    if btn.rect.contains(mx, my) {
                        state.hovered_tooltip = Some(
                            if state.config.is_zh() {
                                btn.tooltip_zh
                            } else {
                                btn.tooltip_en
                            }
                            .to_string(),
                        );
                        break;
                    }
                }

                let bounds = state.screen_bounds();
                match state.drag {
                    DragMode::None => {
                        if !state.selection_confirmed && state.selection.is_none() {
                            let cands = state
                                .detector
                                .detect(
                                    mx,
                                    my,
                                    &state.screen,
                                    state.config.snip.auto_detect_windows,
                                    state.config.snip.auto_detect_ui_elements,
                                )
                                .to_vec();
                            state.detect_candidates = cands;
                            state.detect_depth = 0;
                        }
                    }
                    DragMode::CreatingSelection { start_x, start_y } => {
                        let mut ex = mx;
                        let mut ey = my;
                        if is_key_down(VK_SHIFT.0) {
                            let dx = ex - start_x;
                            let dy = ey - start_y;
                            let side = dx.abs().max(dy.abs());
                            ex = start_x + side * if dx >= 0 { 1 } else { -1 };
                            ey = start_y + side * if dy >= 0 { 1 } else { -1 };
                        }
                        state.selection =
                            Some(RectI::from_points(start_x, start_y, ex, ey).clamp_to(bounds));
                    }
                    DragMode::MovingSelection { offset_x, offset_y } => {
                        if let Some(mut sel) = state.selection {
                            sel.x = (mx - offset_x).clamp(0, (bounds.w - sel.w).max(0));
                            sel.y = (my - offset_y).clamp(0, (bounds.h - sel.h).max(0));
                            state.selection = Some(sel);
                            state.rebuild_toolbar_layout();
                        }
                    }
                    DragMode::ResizingHandle { handle } => {
                        if let Some(sel) = state.selection {
                            let mut x0 = sel.x;
                            let mut y0 = sel.y;
                            let mut x1 = sel.right();
                            let mut y1 = sel.bottom();
                            match handle {
                                0 => { x0 = mx; y0 = my; }
                                1 => { y0 = my; }
                                2 => { x1 = mx; y0 = my; }
                                3 => { x1 = mx; }
                                4 => { x1 = mx; y1 = my; }
                                5 => { y1 = my; }
                                6 => { x0 = mx; y1 = my; }
                                7 => { x0 = mx; }
                                _ => {}
                            }
                            let nr = RectI::from_points(x0, y0, x1, y1).clamp_to(bounds);
                            if nr.w >= 4 && nr.h >= 4 {
                                state.selection = Some(nr);
                                state.rebuild_toolbar_layout();
                            }
                        }
                    }
                    DragMode::MovingAnnotation { idx, last_x, last_y } => {
                        let dx = mx as f32 - last_x;
                        let dy = my as f32 - last_y;
                        if let Some(item) = state.annotations.items.get_mut(idx) {
                            item.translate(dx, dy);
                        }
                        state.drag = DragMode::MovingAnnotation {
                            idx,
                            last_x: mx as f32,
                            last_y: my as f32,
                        };
                    }
                    DragMode::DrawingTool { start_x, start_y } => {
                        let mut ex = mx as f32;
                        let mut ey = my as f32;
                        if is_key_down(VK_SHIFT.0)
                            && matches!(
                                state.active_tool,
                                ToolKind::Rect | ToolKind::Ellipse | ToolKind::Line | ToolKind::Arrow
                            )
                        {
                            let dx = ex - start_x;
                            let dy = ey - start_y;
                            if matches!(state.active_tool, ToolKind::Line | ToolKind::Arrow) {
                                let angle = dy.atan2(dx);
                                let snapped = (angle / (std::f32::consts::FRAC_PI_4)).round()
                                    * std::f32::consts::FRAC_PI_4;
                                let len = (dx * dx + dy * dy).sqrt();
                                ex = start_x + snapped.cos() * len;
                                ey = start_y + snapped.sin() * len;
                            } else {
                                let side = dx.abs().max(dy.abs());
                                ex = start_x + side * dx.signum();
                                ey = start_y + side * dy.signum();
                            }
                        }
                        match &mut state.draft_item {
                            Some(
                                AnnotationItem::Rect { x2, y2, .. }
                                | AnnotationItem::Ellipse { x2, y2, .. }
                                | AnnotationItem::Line { x2, y2, .. }
                                | AnnotationItem::Arrow { x2, y2, .. }
                                | AnnotationItem::MosaicRect { x2, y2, .. }
                                | AnnotationItem::BlurRect { x2, y2, .. },
                            ) => {
                                *x2 = ex;
                                *y2 = ey;
                            }
                            Some(
                                AnnotationItem::Freehand { points, .. }
                                | AnnotationItem::MosaicBrush { points, .. }
                                | AnnotationItem::BlurBrush { points, .. }
                                | AnnotationItem::EraserStroke { points, .. },
                            ) => {
                                points.push((ex, ey));
                            }
                            _ => {}
                        }
                    }
                }
                state.invalidate();
            });
            return LRESULT(0);
        }
        WM_LBUTTONDOWN => {
            let mx = (lparam.0 & 0xFFFF) as i16 as i32;
            let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let mut pending_action: Option<ToolbarAction> = None;

            ACTIVE_SNIP.with(|slot| {
                let Ok(mut guard) = slot.try_borrow_mut() else {
                    return;
                };
                let Some(state) = guard.as_mut() else {
                    return;
                };
                state.mouse_x = mx;
                state.mouse_y = my;

                // 1. Toolbar hit test
                for btn in &state.toolbar_buttons {
                    if btn.rect.contains(mx, my) {
                        pending_action = Some(btn.action);
                        return;
                    }
                }

                // 2. Style sub-bar hit test
                for ctrl in &state.subbar_controls {
                    if ctrl.rect.contains(mx, my) {
                        match ctrl.kind {
                            SubControlKind::Color(c) => state.style.color = c,
                            SubControlKind::Thickness(v) => {
                                if state.active_tool == ToolKind::Text {
                                    state.style.font_size = v * 3.0 + 12.0;
                                } else {
                                    state.style.stroke_width = v;
                                    state.style.privacy_strength = (v * 2.5 + 4.0) as i32;
                                }
                            }
                            SubControlKind::ToggleFilled => state.style.filled = !state.style.filled,
                            SubControlKind::TogglePrivacyMode => {
                                state.style.privacy_brush_mode = !state.style.privacy_brush_mode
                            }
                            SubControlKind::ToggleBold => state.style.bold = !state.style.bold,
                        }
                        state.invalidate();
                        return;
                    }
                }

                // Commit any live text draft when clicking outside
                if state.text_draft.is_some() {
                    state.commit_text_draft();
                }

                // 3. Resize handles
                if state.selection_confirmed {
                    if let Some(h) = state.hit_handle(mx, my) {
                        state.drag = DragMode::ResizingHandle { handle: h };
                        SetCapture(hwnd);
                        return;
                    }
                }

                // 4. Inside confirmed selection: draw tool or move annotation / move selection
                if state.selection_confirmed {
                    if let Some(sel) = state.selection {
                        if sel.contains(mx, my) {
                            let fx = mx as f32;
                            let fy = my as f32;
                            match state.active_tool {
                                ToolKind::None => {
                                    if let Some(hit) = state.annotations.hit_test(fx, fy) {
                                        state.annotations.selected = Some(hit);
                                        state.drag = DragMode::MovingAnnotation {
                                            idx: hit,
                                            last_x: fx,
                                            last_y: fy,
                                        };
                                    } else {
                                        state.annotations.selected = None;
                                        state.drag = DragMode::MovingSelection {
                                            offset_x: mx - sel.x,
                                            offset_y: my - sel.y,
                                        };
                                    }
                                    SetCapture(hwnd);
                                    state.invalidate();
                                    return;
                                }
                                ToolKind::Text => {
                                    state.text_draft = Some(TextDraft {
                                        x: fx,
                                        y: fy - state.style.font_size * 0.5,
                                        text: String::new(),
                                    });
                                    state.invalidate();
                                    return;
                                }
                                ToolKind::StepNumber => {
                                    let num = state.annotations.next_step_number();
                                    state.annotations.push(AnnotationItem::StepNumber {
                                        x: fx,
                                        y: fy,
                                        number: num,
                                        color: state.style.color,
                                        radius: (state.style.stroke_width * 2.2 + 10.0).clamp(11.0, 22.0),
                                    });
                                    state.invalidate();
                                    return;
                                }
                                tool => {
                                    let s = &state.style;
                                    let item = match tool {
                                        ToolKind::Rect => AnnotationItem::Rect {
                                            x1: fx, y1: fy, x2: fx, y2: fy,
                                            color: s.color, width: s.stroke_width, filled: s.filled,
                                        },
                                        ToolKind::Ellipse => AnnotationItem::Ellipse {
                                            x1: fx, y1: fy, x2: fx, y2: fy,
                                            color: s.color, width: s.stroke_width, filled: s.filled,
                                        },
                                        ToolKind::Line => AnnotationItem::Line {
                                            x1: fx, y1: fy, x2: fx, y2: fy,
                                            color: s.color, width: s.stroke_width,
                                        },
                                        ToolKind::Arrow => AnnotationItem::Arrow {
                                            x1: fx, y1: fy, x2: fx, y2: fy,
                                            color: s.color, width: s.stroke_width,
                                        },
                                        ToolKind::Pencil => AnnotationItem::Freehand {
                                            points: vec![(fx, fy)],
                                            color: s.color,
                                            alpha: 255,
                                            width: s.stroke_width,
                                        },
                                        ToolKind::Marker => AnnotationItem::Freehand {
                                            points: vec![(fx, fy)],
                                            color: s.color,
                                            alpha: 105,
                                            width: (s.stroke_width * 4.0).max(14.0),
                                        },
                                        ToolKind::Mosaic => {
                                            if s.privacy_brush_mode {
                                                AnnotationItem::MosaicBrush {
                                                    points: vec![(fx, fy)],
                                                    radius: (s.stroke_width * 3.0 + 8.0).max(10.0),
                                                    block: s.privacy_strength.max(6),
                                                }
                                            } else {
                                                AnnotationItem::MosaicRect {
                                                    x1: fx, y1: fy, x2: fx, y2: fy,
                                                    block: s.privacy_strength.max(6),
                                                }
                                            }
                                        }
                                        ToolKind::Blur => {
                                            if s.privacy_brush_mode {
                                                AnnotationItem::BlurBrush {
                                                    points: vec![(fx, fy)],
                                                    radius: (s.stroke_width * 3.0 + 8.0).max(10.0),
                                                    strength: s.privacy_strength.max(5),
                                                }
                                            } else {
                                                AnnotationItem::BlurRect {
                                                    x1: fx, y1: fy, x2: fx, y2: fy,
                                                    radius: s.privacy_strength.max(5),
                                                }
                                            }
                                        }
                                        ToolKind::Eraser => AnnotationItem::EraserStroke {
                                            points: vec![(fx, fy)],
                                            radius: (s.stroke_width * 3.0 + 8.0).max(10.0),
                                        },
                                        _ => return,
                                    };
                                    state.draft_item = Some(item);
                                    state.drag = DragMode::DrawingTool {
                                        start_x: fx,
                                        start_y: fy,
                                    };
                                    SetCapture(hwnd);
                                    state.invalidate();
                                    return;
                                }
                            }
                        }
                    }
                }

                // 5. Start creating a new selection
                if !state.selection_confirmed {
                    state.drag = DragMode::CreatingSelection {
                        start_x: mx,
                        start_y: my,
                    };
                    SetCapture(hwnd);
                }
            });

            if let Some(action) = pending_action {
                match action {
                    ToolbarAction::Tool(t) => {
                        ACTIVE_SNIP.with(|slot| {
                            if let Some(state) = slot.borrow_mut().as_mut() {
                                state.commit_text_draft();
                                state.active_tool = if state.active_tool == t {
                                    ToolKind::None
                                } else {
                                    t
                                };
                                state.annotations.selected = None;
                                state.rebuild_toolbar_layout();
                                state.invalidate();
                            }
                        });
                    }
                    ToolbarAction::Undo => {
                        ACTIVE_SNIP.with(|slot| {
                            if let Some(state) = slot.borrow_mut().as_mut() {
                                state.annotations.undo();
                                state.invalidate();
                            }
                        });
                    }
                    ToolbarAction::Redo => {
                        ACTIVE_SNIP.with(|slot| {
                            if let Some(state) = slot.borrow_mut().as_mut() {
                                state.annotations.redo();
                                state.invalidate();
                            }
                        });
                    }
                    ToolbarAction::Copy => trigger_copy_action(),
                    ToolbarAction::Pin => trigger_pin_action(),
                    ToolbarAction::Ocr => trigger_ocr_action(),
                    ToolbarAction::QuickSave => trigger_quick_save_action(),
                    ToolbarAction::Save => trigger_save_as_action(),
                    ToolbarAction::Cancel => finish_snip(SnipOutcome::Cancelled),
                }
            }
            return LRESULT(0);
        }
        WM_LBUTTONUP => {
            let mut should_instant_copy = false;
            ACTIVE_SNIP.with(|slot| {
                let Ok(mut guard) = slot.try_borrow_mut() else {
                    return;
                };
                let Some(state) = guard.as_mut() else {
                    return;
                };
                let _ = ReleaseCapture();
                match state.drag {
                    DragMode::CreatingSelection { start_x, start_y } => {
                        let moved =
                            (state.mouse_x - start_x).abs() + (state.mouse_y - start_y).abs();
                        if moved < 5 {
                            // Click-to-select auto-detected window/UI element!
                            if let Some(hrect) = state.current_hover_rect() {
                                state.selection = Some(hrect);
                                state.selection_confirmed = true;
                            }
                        } else if let Some(sel) = state.selection {
                            if sel.w >= 4 && sel.h >= 4 {
                                state.selection_confirmed = true;
                            } else {
                                state.selection = None;
                            }
                        }
                        state.rebuild_toolbar_layout();
                        if state.selection_confirmed && state.instant_copy_mode {
                            should_instant_copy = true;
                        }
                    }
                    DragMode::DrawingTool { .. } => {
                        if let Some(item) = state.draft_item.take() {
                            state.annotations.push(item);
                        }
                    }
                    _ => {}
                }
                state.drag = DragMode::None;
                state.invalidate();
            });
            if should_instant_copy {
                trigger_copy_action();
            }
            return LRESULT(0);
        }
        WM_LBUTTONDBLCLK => {
            let mx = (lparam.0 & 0xFFFF) as i16 as i32;
            let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let action = ACTIVE_SNIP.with(|slot| {
                let guard = slot.borrow();
                let state = guard.as_ref()?;
                if state.toolbar_rect.contains(mx, my) || state.subbar_rect.contains(mx, my) {
                    return None;
                }
                if state.selection_confirmed && state.active_tool == ToolKind::None {
                    if let Some(sel) = state.selection {
                        if sel.contains(mx, my) {
                            return Some(state.config.snip.double_click_action.clone());
                        }
                    }
                }
                None
            });
            if let Some(act) = action {
                match act.as_str() {
                    "pin" => trigger_pin_action(),
                    "save" => trigger_quick_save_action(),
                    _ => trigger_copy_action(),
                }
            }
            return LRESULT(0);
        }
        WM_RBUTTONDOWN => {
            let mx = (lparam.0 & 0xFFFF) as i16 as i32;
            let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;

            enum RightClickMode {
                Handled,
                ShowFrozenMenu(bool),
                Cancel,
            }

            let mode = ACTIVE_SNIP.with(|slot| {
                let Ok(mut guard) = slot.try_borrow_mut() else {
                    return RightClickMode::Handled;
                };
                let Some(state) = guard.as_mut() else {
                    return RightClickMode::Cancel;
                };
                if state.text_draft.is_some() {
                    state.commit_text_draft();
                    state.invalidate();
                    return RightClickMode::Handled;
                }
                if state.active_tool != ToolKind::None {
                    state.active_tool = ToolKind::None;
                    state.rebuild_toolbar_layout();
                    state.invalidate();
                    return RightClickMode::Handled;
                }
                if state.selection_confirmed {
                    if let Some(sel) = state.selection {
                        if sel.contains(mx, my) {
                            return RightClickMode::ShowFrozenMenu(state.config.is_zh());
                        }
                    }
                    state.selection = None;
                    state.selection_confirmed = false;
                    state.annotations = AnnotationDoc::default();
                    state.history_view_idx = None;
                    state.rebuild_toolbar_layout();
                    state.invalidate();
                    return RightClickMode::Handled;
                }
                RightClickMode::Cancel
            });

            match mode {
                RightClickMode::Handled => {}
                RightClickMode::Cancel => finish_snip(SnipOutcome::Cancelled),
                RightClickMode::ShowFrozenMenu(zh) => {
                    const SM_OCR: u32 = 6001;
                    const SM_COPY: u32 = 6002;
                    const SM_PIN: u32 = 6003;
                    const SM_QUICKSAVE: u32 = 6004;
                    const SM_SAVEAS: u32 = 6005;
                    const SM_RESELECT: u32 = 6006;
                    const SM_CANCEL: u32 = 6007;

                    let cmd = if let Ok(hmenu) = CreatePopupMenu() {
                        let add = |id: u32, lbl: &str| {
                            let w = to_wide(lbl);
                            let _ = AppendMenuW(hmenu, MF_STRING, id as usize, PCWSTR(w.as_ptr()));
                        };
                        add(SM_OCR, if zh { "图片转文字 (OCR)\tO" } else { "Image to Text (OCR)\tO" });
                        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
                        add(SM_COPY, if zh { "复制到剪贴板\tEnter" } else { "Copy\tEnter" });
                        add(SM_PIN, if zh { "贴到屏幕\tF3" } else { "Pin to Screen\tF3" });
                        add(SM_QUICKSAVE, if zh { "快速保存\tCtrl+Shift+S" } else { "Quick Save" });
                        add(SM_SAVEAS, if zh { "另存为...\tCtrl+S" } else { "Save As..." });
                        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
                        add(SM_RESELECT, if zh { "重新框选" } else { "Reselect Region" });
                        add(SM_CANCEL, if zh { "取消截屏\tEsc" } else { "Cancel\tEsc" });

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
                    } else {
                        0
                    };

                    match cmd {
                        SM_OCR => trigger_ocr_action(),
                        SM_COPY => trigger_copy_action(),
                        SM_PIN => trigger_pin_action(),
                        SM_QUICKSAVE => trigger_quick_save_action(),
                        SM_SAVEAS => trigger_save_as_action(),
                        SM_RESELECT => {
                            ACTIVE_SNIP.with(|slot| {
                                if let Ok(mut g) = slot.try_borrow_mut() {
                                    if let Some(state) = g.as_mut() {
                                        state.selection = None;
                                        state.selection_confirmed = false;
                                        state.annotations = AnnotationDoc::default();
                                        state.rebuild_toolbar_layout();
                                        state.invalidate();
                                    }
                                }
                            });
                        }
                        SM_CANCEL => finish_snip(SnipOutcome::Cancelled),
                        _ => {}
                    }
                }
            }
            return LRESULT(0);
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as i32;
            ACTIVE_SNIP.with(|slot| {
                let mut guard = slot.borrow_mut();
                let Some(state) = guard.as_mut() else {
                    return;
                };
                if !state.selection_confirmed && !state.detect_candidates.is_empty() {
                    // Scroll cycles through nested UI element hierarchy!
                    if delta > 0 {
                        state.detect_depth = (state.detect_depth + 1)
                            .min(state.detect_candidates.len().saturating_sub(1));
                    } else {
                        state.detect_depth = state.detect_depth.saturating_sub(1);
                    }
                    state.invalidate();
                } else if state.active_tool != ToolKind::None {
                    // Scroll adjusts brush/font size smoothly
                    let step = if delta > 0 { 1.0 } else { -1.0 };
                    if state.active_tool == ToolKind::Text {
                        state.style.font_size = (state.style.font_size + step * 2.0).clamp(10.0, 72.0);
                    } else {
                        state.style.stroke_width = (state.style.stroke_width + step).clamp(1.0, 24.0);
                        state.style.privacy_strength =
                            (state.style.privacy_strength + step as i32 * 2).clamp(4, 30);
                    }
                    state.invalidate();
                }
            });
            return LRESULT(0);
        }
        WM_CHAR => {
            let ch = char::from_u32(wparam.0 as u32);
            let handled = ACTIVE_SNIP.with(|slot| {
                let mut guard = slot.borrow_mut();
                let Some(state) = guard.as_mut() else {
                    return false;
                };
                if let Some(td) = state.text_draft.as_mut() {
                    if let Some(c) = ch {
                        if c == '\x08' {
                            td.text.pop();
                        } else if c == '\r' {
                            td.text.push('\n');
                        } else if !c.is_control() {
                            td.text.push(c);
                        }
                        state.invalidate();
                    }
                    return true;
                }
                false
            });
            if handled {
                return LRESULT(0);
            }
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            let ctrl = is_key_down(VK_CONTROL.0);
            let shift = is_key_down(VK_SHIFT.0);

            // Handle live text input keys first
            let in_text = ACTIVE_SNIP.with(|s| {
                s.borrow()
                    .as_ref()
                    .map(|st| st.text_draft.is_some())
                    .unwrap_or(false)
            });
            if in_text {
                if vk == VK_F1.0 {
                return LRESULT(0);
            }
            if vk == VK_ESCAPE.0 {
                    ACTIVE_SNIP.with(|s| {
                        if let Some(st) = s.borrow_mut().as_mut() {
                            st.text_draft = None;
                            st.invalidate();
                        }
                    });
                    return LRESULT(0);
                }
                if vk == VK_RETURN.0 && ctrl {
                    ACTIVE_SNIP.with(|s| {
                        if let Some(st) = s.borrow_mut().as_mut() {
                            st.commit_text_draft();
                            st.invalidate();
                        }
                    });
                    return LRESULT(0);
                }
                if vk == VK_BACK.0 {
                    return LRESULT(0);
                }
                return LRESULT(0);
            }

            if vk == VK_F1.0 {
                return LRESULT(0);
            }
            if vk == VK_ESCAPE.0 {
                finish_snip(SnipOutcome::Cancelled);
                return LRESULT(0);
            }
            if vk == VK_RETURN.0 {
                trigger_copy_action();
                return LRESULT(0);
            }
            if vk == VK_F3.0 || (ctrl && vk == b'T' as u16) {
                trigger_pin_action();
                return LRESULT(0);
            }
            if !ctrl && vk == b'O' as u16 {
                let confirmed = ACTIVE_SNIP.with(|s| {
                    s.try_borrow()
                        .ok()
                        .and_then(|g| g.as_ref().map(|st| st.selection_confirmed))
                        .unwrap_or(false)
                });
                if confirmed {
                    trigger_ocr_action();
                    return LRESULT(0);
                }
            }
            if ctrl && vk == b'C' as u16 {
                trigger_copy_action();
                return LRESULT(0);
            }
            if ctrl && shift && vk == b'S' as u16 {
                trigger_quick_save_action();
                return LRESULT(0);
            }
            if ctrl && vk == b'S' as u16 {
                trigger_save_as_action();
                return LRESULT(0);
            }

            let mut color_copied: Option<String> = None;
            ACTIVE_SNIP.with(|slot| {
                let mut guard = slot.borrow_mut();
                let Some(state) = guard.as_mut() else {
                    return;
                };
                if ctrl && vk == b'Z' as u16 {
                    state.annotations.undo();
                    state.invalidate();
                    return;
                }
                if ctrl && vk == b'Y' as u16 {
                    state.annotations.redo();
                    state.invalidate();
                    return;
                }
                if ctrl && vk == b'A' as u16 {
                    state.selection = Some(state.screen_bounds());
                    state.selection_confirmed = true;
                    state.rebuild_toolbar_layout();
                    state.invalidate();
                    return;
                }
                // Shift cycles magnifier color format (HEX -> RGB -> HSL)
                if vk == VK_SHIFT.0 {
                    state.color_format = match state.color_format.as_str() {
                        "HEX" => "RGB".to_string(),
                        "RGB" => "HSL".to_string(),
                        _ => "HEX".to_string(),
                    };
                    state.invalidate();
                    return;
                }
                // 'C' copies pixel color under cursor (classic Snipaste!)
                if !ctrl && vk == b'C' as u16 {
                    let px = state.screen.image.get_pixel(state.mouse_x, state.mouse_y);
                    let s = format_color(px[0], px[1], px[2], &state.color_format);
                    let _ = copy_text_to_clipboard(&s);
                    color_copied = Some(s);
                    return;
                }
                // Tab cycles UI auto-detect hierarchy
                if vk == VK_TAB.0 && !state.selection_confirmed && !state.detect_candidates.is_empty() {
                    state.detect_depth = (state.detect_depth + 1) % state.detect_candidates.len();
                    state.invalidate();
                    return;
                }
                // ',' (0xBC) and '.' (0xBE) replay Snip History!
                if vk == 0xBC {
                    state.load_history_delta(-1);
                    return;
                }
                if vk == 0xBE {
                    state.load_history_delta(1);
                    return;
                }
                // Delete selected annotation
                if vk == VK_DELETE.0 {
                    if let Some(idx) = state.annotations.selected.take() {
                        if idx < state.annotations.items.len() {
                            let removed = state.annotations.items.remove(idx);
                            state.annotations.redo_stack.push(removed);
                            state.invalidate();
                        }
                    }
                    return;
                }
                // WASD pixel-level cursor nudging (classic Snipaste!)
                if !ctrl && !state.selection_confirmed {
                    let step = if shift { 10 } else { 1 };
                    let (dx, dy) = match vk {
                        x if x == b'W' as u16 => (0, -step),
                        x if x == b'S' as u16 => (0, step),
                        x if x == b'A' as u16 => (-step, 0),
                        x if x == b'D' as u16 => (step, 0),
                        _ => (0, 0),
                    };
                    if dx != 0 || dy != 0 {
                        let _ = SetCursorPos(
                            state.screen.virtual_x + state.mouse_x + dx,
                            state.screen.virtual_y + state.mouse_y + dy,
                        );
                        return;
                    }
                }
                // Arrow keys nudge selection position (or resize with Ctrl)
                if state.selection_confirmed {
                    let step = if shift { 10 } else { 1 };
                    let bounds = state.screen_bounds();
                    if let Some(mut sel) = state.selection {
                        let mut changed = true;
                        match vk {
                            x if x == VK_LEFT.0 => {
                                if ctrl { sel.w = (sel.w - step).max(4); } else { sel.x = (sel.x - step).max(0); }
                            }
                            x if x == VK_RIGHT.0 => {
                                if ctrl { sel.w = (sel.w + step).min(bounds.w - sel.x); } else { sel.x = (sel.x + step).min(bounds.w - sel.w); }
                            }
                            x if x == VK_UP.0 => {
                                if ctrl { sel.h = (sel.h - step).max(4); } else { sel.y = (sel.y - step).max(0); }
                            }
                            x if x == VK_DOWN.0 => {
                                if ctrl { sel.h = (sel.h + step).min(bounds.h - sel.y); } else { sel.y = (sel.y + step).min(bounds.h - sel.h); }
                            }
                            _ => changed = false,
                        }
                        if changed {
                            state.selection = Some(sel);
                            state.rebuild_toolbar_layout();
                            state.invalidate();
                            return;
                        }
                    }

                    // Tool hotkeys 1..8, T, N, E, Space
                    let chosen = match vk {
                        x if x == b'1' as u16 => Some(ToolKind::Rect),
                        x if x == b'2' as u16 => Some(ToolKind::Ellipse),
                        x if x == b'3' as u16 => Some(ToolKind::Line),
                        x if x == b'4' as u16 => Some(ToolKind::Arrow),
                        x if x == b'5' as u16 => Some(ToolKind::Pencil),
                        x if x == b'6' as u16 => Some(ToolKind::Marker),
                        x if x == b'7' as u16 => Some(ToolKind::Mosaic),
                        x if x == b'8' as u16 => Some(ToolKind::Blur),
                        x if x == b'T' as u16 => Some(ToolKind::Text),
                        x if x == b'N' as u16 => Some(ToolKind::StepNumber),
                        x if x == b'E' as u16 => Some(ToolKind::Eraser),
                        x if x == VK_SPACE.0 => Some(ToolKind::None),
                        _ => None,
                    };
                    if let Some(t) = chosen {
                        state.active_tool = t;
                        state.rebuild_toolbar_layout();
                        state.invalidate();
                    }
                }
            });

            if let Some(col_txt) = color_copied {
                finish_snip(SnipOutcome::ColorCopied { text: col_txt });
            }
            return LRESULT(0);
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}
