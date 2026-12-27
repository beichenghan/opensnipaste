use crate::render::RgbaImage;
use std::time::Instant;
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EnumDisplayMonitors,
    GetDC, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT,
    DIB_RGB_COLORS, HDC, HMONITOR, SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DrawIconEx, EnumChildWindows, EnumWindows, GetCursorInfo, GetIconInfo, GetSystemMetrics,
    GetWindowLongW, GetWindowRect, IsIconic, IsWindowVisible, CURSORINFO, CURSOR_SHOWING,
    DI_NORMAL, GWL_EXSTYLE, ICONINFO, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN, WS_EX_TOOLWINDOW,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RectI {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl RectI {
    pub fn from_points(x1: i32, y1: i32, x2: i32, y2: i32) -> Self {
        let min_x = x1.min(x2);
        let min_y = y1.min(y2);
        let max_x = x1.max(x2);
        let max_y = y1.max(y2);
        Self {
            x: min_x,
            y: min_y,
            w: (max_x - min_x).max(0),
            h: (max_y - min_y).max(0),
        }
    }

    pub fn right(&self) -> i32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }

    pub fn area(&self) -> i64 {
        (self.w.max(0) as i64) * (self.h.max(0) as i64)
    }

    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }

    pub fn clamp_to(&self, bounds: RectI) -> Self {
        let br = bounds.right().max(bounds.x);
        let bb = bounds.bottom().max(bounds.y);
        let x0 = self.x.clamp(bounds.x, br);
        let y0 = self.y.clamp(bounds.y, bb);
        let x1 = self.right().clamp(bounds.x, br);
        let y1 = self.bottom().clamp(bounds.y, bb);
        Self {
            x: x0,
            y: y0,
            w: (x1 - x0).max(0),
            h: (y1 - y0).max(0),
        }
    }
}

#[derive(Clone)]
pub struct CapturedScreen {
    pub virtual_x: i32,
    pub virtual_y: i32,
    pub width: u32,
    pub height: u32,
    pub image: RgbaImage,
    pub monitors: Vec<RectI>,       // overlay-local coords
    pub windows: Vec<RectI>,        // overlay-local coords, top-to-bottom Z order
    pub child_controls: Vec<RectI>, // overlay-local coords of child UI controls inside visible windows
}

pub fn capture_screen(include_cursor: bool) -> Result<CapturedScreen, String> {
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if vw <= 0 || vh <= 0 {
            return Err("Invalid virtual screen dimensions".to_string());
        }

        let screen_dc = GetDC(HWND(std::ptr::null_mut()));
        let mem_dc = CreateCompatibleDC(screen_dc);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: vw,
                biHeight: -vh, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let hbmp = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            .map_err(|e| format!("CreateDIBSection failed: {}", e))?;
        let old = SelectObject(mem_dc, hbmp);

        BitBlt(mem_dc, 0, 0, vw, vh, screen_dc, vx, vy, SRCCOPY | CAPTUREBLT)
            .map_err(|e| format!("BitBlt failed: {}", e))?;

        if include_cursor {
            let mut ci = CURSORINFO {
                cbSize: std::mem::size_of::<CURSORINFO>() as u32,
                ..Default::default()
            };
            if GetCursorInfo(&mut ci).is_ok() && (ci.flags.0 & CURSOR_SHOWING.0) != 0 {
                let mut ii = ICONINFO::default();
                let (hx, hy) = if GetIconInfo(ci.hCursor, &mut ii).is_ok() {
                    let _ = DeleteObject(ii.hbmColor);
                    let _ = DeleteObject(ii.hbmMask);
                    (ii.xHotspot as i32, ii.yHotspot as i32)
                } else {
                    (0, 0)
                };
                let _ = DrawIconEx(
                    mem_dc,
                    ci.ptScreenPos.x - vx - hx,
                    ci.ptScreenPos.y - vy - hy,
                    ci.hCursor,
                    0,
                    0,
                    0,
                    None,
                    DI_NORMAL,
                );
            }
        }

        let total_bytes = (vw as usize) * (vh as usize) * 4;
        let bgra = std::slice::from_raw_parts(bits as *const u8, total_bytes);
        let mut rgba = vec![0u8; total_bytes];
        for (s, d) in bgra.chunks_exact(4).zip(rgba.chunks_exact_mut(4)) {
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            d[3] = 255;
        }

        SelectObject(mem_dc, old);
        let _ = DeleteObject(hbmp);
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(HWND(std::ptr::null_mut()), screen_dc);

        let bounds = RectI {
            x: 0,
            y: 0,
            w: vw,
            h: vh,
        };
        let monitors = collect_monitors(vx, vy, bounds);
        let (windows, child_controls) = collect_windows_and_controls(vx, vy, bounds);

        Ok(CapturedScreen {
            virtual_x: vx,
            virtual_y: vy,
            width: vw as u32,
            height: vh as u32,
            image: RgbaImage {
                width: vw as u32,
                height: vh as u32,
                data: rgba,
            },
            monitors,
            windows,
            child_controls,
        })
    }
}

struct MonitorEnumCtx {
    vx: i32,
    vy: i32,
    bounds: RectI,
    out: Vec<RectI>,
}

unsafe extern "system" fn enum_monitor_cb(
    _hmon: HMONITOR,
    _hdc: HDC,
    rc: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut MonitorEnumCtx);
    if !rc.is_null() {
        let r = *rc;
        let rect = RectI {
            x: r.left - ctx.vx,
            y: r.top - ctx.vy,
            w: r.right - r.left,
            h: r.bottom - r.top,
        }
        .clamp_to(ctx.bounds);
        if rect.w > 0 && rect.h > 0 {
            ctx.out.push(rect);
        }
    }
    BOOL(1)
}

fn collect_monitors(vx: i32, vy: i32, bounds: RectI) -> Vec<RectI> {
    let mut ctx = MonitorEnumCtx {
        vx,
        vy,
        bounds,
        out: Vec::new(),
    };
    unsafe {
        let _ = EnumDisplayMonitors(
            HDC::default(),
            None,
            Some(enum_monitor_cb),
            LPARAM(&mut ctx as *mut _ as isize),
        );
    }
    if ctx.out.is_empty() {
        ctx.out.push(bounds);
    }
    ctx.out
}

struct ChildEnumCtx {
    vx: i32,
    vy: i32,
    parent_rect: RectI,
    out: Vec<RectI>,
}

unsafe extern "system" fn enum_child_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut ChildEnumCtx);
    if ctx.out.len() >= 120 {
        return BOOL(0);
    }
    if !IsWindowVisible(hwnd).as_bool() {
        return BOOL(1);
    }
    let mut rc = RECT::default();
    if GetWindowRect(hwnd, &mut rc).is_ok() {
        let rect = RectI {
            x: rc.left - ctx.vx,
            y: rc.top - ctx.vy,
            w: rc.right - rc.left,
            h: rc.bottom - rc.top,
        }
        .clamp_to(ctx.parent_rect);
        if rect.w >= 12 && rect.h >= 12 && rect != ctx.parent_rect && !ctx.out.contains(&rect) {
            ctx.out.push(rect);
        }
    }
    BOOL(1)
}

struct WindowEnumCtx {
    vx: i32,
    vy: i32,
    bounds: RectI,
    windows: Vec<RectI>,
    controls: Vec<RectI>,
}

unsafe extern "system" fn enum_window_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut WindowEnumCtx);
    if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
        return BOOL(1);
    }
    let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
        return BOOL(1);
    }
    let mut cloaked: u32 = 0;
    if DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED,
        &mut cloaked as *mut u32 as *mut _,
        std::mem::size_of::<u32>() as u32,
    )
    .is_ok()
        && cloaked != 0
    {
        return BOOL(1);
    }

    let mut rc = RECT::default();
    let got_dwm = DwmGetWindowAttribute(
        hwnd,
        DWMWA_EXTENDED_FRAME_BOUNDS,
        &mut rc as *mut RECT as *mut _,
        std::mem::size_of::<RECT>() as u32,
    )
    .is_ok();
    if !got_dwm && GetWindowRect(hwnd, &mut rc).is_err() {
        return BOOL(1);
    }

    let rect = RectI {
        x: rc.left - ctx.vx,
        y: rc.top - ctx.vy,
        w: rc.right - rc.left,
        h: rc.bottom - rc.top,
    }
    .clamp_to(ctx.bounds);

    if rect.w >= 16 && rect.h >= 16 {
        // Collect child UI controls for top 10 visible windows in Z-order (fast, zero COM re-entrancy!)
        if ctx.windows.len() < 10 && ctx.controls.len() < 300 {
            let mut child_ctx = ChildEnumCtx {
                vx: ctx.vx,
                vy: ctx.vy,
                parent_rect: rect,
                out: Vec::new(),
            };
            let _ = EnumChildWindows(
                hwnd,
                Some(enum_child_cb),
                LPARAM(&mut child_ctx as *mut _ as isize),
            );
            ctx.controls.extend(child_ctx.out);
        }
        ctx.windows.push(rect);
    }
    BOOL(1)
}

fn collect_windows_and_controls(vx: i32, vy: i32, bounds: RectI) -> (Vec<RectI>, Vec<RectI>) {
    let mut ctx = WindowEnumCtx {
        vx,
        vy,
        bounds,
        windows: Vec::new(),
        controls: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(enum_window_cb), LPARAM(&mut ctx as *mut _ as isize));
    }
    (ctx.windows, ctx.controls)
}

/// Pure Win32 pre-captured window & child-control auto-detector (zero COM re-entrancy, zero lag!)
pub struct UiElementDetector {
    last_pt: Option<(i32, i32)>,
    last_query: Instant,
    cached: Vec<RectI>,
}

impl UiElementDetector {
    pub fn new() -> Self {
        Self {
            last_pt: None,
            last_query: Instant::now(),
            cached: Vec::new(),
        }
    }

    /// Returns candidate bounding rects at overlay-local `(lx, ly)`, ordered smallest -> largest
    pub fn detect(
        &mut self,
        lx: i32,
        ly: i32,
        screen: &CapturedScreen,
        detect_windows: bool,
        detect_ui_elements: bool,
    ) -> &[RectI] {
        if let Some((px, py)) = self.last_pt {
            let moved = lx.abs_diff(px).saturating_add(ly.abs_diff(py));
            if moved <= 2 && !self.cached.is_empty() {
                return &self.cached;
            }
            if moved <= 8 && self.last_query.elapsed().as_millis() < 16 && !self.cached.is_empty() {
                return &self.cached;
            }
        }
        self.last_pt = Some((lx, ly));
        self.last_query = Instant::now();
        self.cached.clear();

        let bounds = RectI {
            x: 0,
            y: 0,
            w: screen.width as i32,
            h: screen.height as i32,
        };
        let mut results: Vec<RectI> = Vec::new();

        // 1. Top-most visible window under cursor (in exact Z-order)
        let top_win = if detect_windows {
            screen.windows.iter().copied().find(|w| w.contains(lx, ly))
        } else {
            None
        };

        // 2. Child UI controls belonging inside that top-most window
        if detect_ui_elements {
            for &c in &screen.child_controls {
                if c.contains(lx, ly) {
                    let belongs = match top_win {
                        Some(tw) => {
                            c.x >= tw.x
                                && c.y >= tw.y
                                && c.right() <= tw.right()
                                && c.bottom() <= tw.bottom()
                        }
                        None => true,
                    };
                    if belongs && !results.contains(&c) {
                        results.push(c);
                    }
                }
            }
        }

        if let Some(tw) = top_win {
            if !results.contains(&tw) {
                results.push(tw);
            }
        }

        // 3. Monitor under cursor
        for &m in &screen.monitors {
            if m.contains(lx, ly) && !results.contains(&m) {
                results.push(m);
            }
        }

        // 4. Full virtual screen
        if !results.contains(&bounds) {
            results.push(bounds);
        }

        results.sort_by_key(|r| r.area());
        results.dedup();
        self.cached = results;
        &self.cached
    }
}
