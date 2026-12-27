use fontdue::{Font, FontSettings};
use once_cell::sync::Lazy;
use std::path::Path;
use tiny_skia::{
    Color, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Rect, Stroke, Transform,
};
use windows::Win32::Foundation::{COLORREF, HWND, POINT, SIZE};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject, SetDIBitsToDevice, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HDC,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, UpdateLayeredWindow, HICON, ICONINFO, ULW_ALPHA,
};

#[derive(Debug, Clone)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>, // Straight RGBA8
}

impl RgbaImage {
    #[allow(dead_code)]
    pub fn new_filled(width: u32, height: u32, color: [u8; 4]) -> Self {
        let mut data = vec![0u8; (width as usize) * (height as usize) * 4];
        for px in data.chunks_exact_mut(4) {
            px.copy_from_slice(&color);
        }
        Self {
            width,
            height,
            data,
        }
    }

    pub fn from_pixmap(pm: &Pixmap) -> Self {
        let w = pm.width();
        let h = pm.height();
        let src = pm.data();
        let mut data = vec![0u8; src.len()];
        for (s, d) in src.chunks_exact(4).zip(data.chunks_exact_mut(4)) {
            let a = s[3];
            if a == 0 {
                d.copy_from_slice(&[0, 0, 0, 0]);
            } else if a == 255 {
                d.copy_from_slice(s);
            } else {
                let af = a as f32 / 255.0;
                d[0] = ((s[0] as f32 / af).min(255.0)) as u8;
                d[1] = ((s[1] as f32 / af).min(255.0)) as u8;
                d[2] = ((s[2] as f32 / af).min(255.0)) as u8;
                d[3] = a;
            }
        }
        Self {
            width: w,
            height: h,
            data,
        }
    }

    pub fn to_pixmap(&self) -> Option<Pixmap> {
        let mut pm = Pixmap::new(self.width.max(1), self.height.max(1))?;
        if self.width == 0 || self.height == 0 {
            return Some(pm);
        }
        let dst = pm.data_mut();
        for (s, d) in self.data.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
            let a = s[3];
            if a == 255 {
                d.copy_from_slice(s);
            } else if a == 0 {
                d.copy_from_slice(&[0, 0, 0, 0]);
            } else {
                let a16 = a as u16;
                d[0] = ((s[0] as u16 * a16 + 127) / 255) as u8;
                d[1] = ((s[1] as u16 * a16 + 127) / 255) as u8;
                d[2] = ((s[2] as u16 * a16 + 127) / 255) as u8;
                d[3] = a;
            }
        }
        Some(pm)
    }

    pub fn get_pixel(&self, x: i32, y: i32) -> [u8; 4] {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return [0, 0, 0, 255];
        }
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        [
            self.data[idx],
            self.data[idx + 1],
            self.data[idx + 2],
            self.data[idx + 3],
        ]
    }

    pub fn crop(&self, x: i32, y: i32, w: i32, h: i32) -> Self {
        let x0 = x.clamp(0, self.width as i32) as u32;
        let y0 = y.clamp(0, self.height as i32) as u32;
        let x1 = (x + w).clamp(0, self.width as i32) as u32;
        let y1 = (y + h).clamp(0, self.height as i32) as u32;
        let cw = x1.saturating_sub(x0).max(1);
        let ch = y1.saturating_sub(y0).max(1);
        let mut out = vec![0u8; (cw as usize) * (ch as usize) * 4];
        if x1 > x0 && y1 > y0 {
            let src_stride = (self.width as usize) * 4;
            let dst_stride = (cw as usize) * 4;
            for row in 0..(ch as usize) {
                let s = ((y0 as usize) + row) * src_stride + (x0 as usize) * 4;
                let d = row * dst_stride;
                out[d..d + dst_stride].copy_from_slice(&self.data[s..s + dst_stride]);
            }
        }
        Self {
            width: cw,
            height: ch,
            data: out,
        }
    }

    pub fn resize(&self, new_w: u32, new_h: u32, smooth: bool) -> Self {
        let nw = new_w.max(1);
        let nh = new_h.max(1);
        if nw == self.width && nh == self.height {
            return self.clone();
        }
        if let Some(buf) = image::RgbaImage::from_raw(self.width, self.height, self.data.clone()) {
            let filter = if smooth {
                image::imageops::FilterType::Triangle
            } else {
                image::imageops::FilterType::Nearest
            };
            let resized = image::imageops::resize(&buf, nw, nh, filter);
            return Self {
                width: nw,
                height: nh,
                data: resized.into_raw(),
            };
        }
        self.clone()
    }

    pub fn rotate90_cw(&self) -> Self {
        let nw = self.height;
        let nh = self.width;
        let mut out = vec![0u8; self.data.len()];
        for y in 0..self.height {
            for x in 0..self.width {
                let s = ((y * self.width + x) * 4) as usize;
                let nx = self.height - 1 - y;
                let ny = x;
                let d = ((ny * nw + nx) * 4) as usize;
                out[d..d + 4].copy_from_slice(&self.data[s..s + 4]);
            }
        }
        Self {
            width: nw,
            height: nh,
            data: out,
        }
    }

    pub fn rotate90_ccw(&self) -> Self {
        let nw = self.height;
        let nh = self.width;
        let mut out = vec![0u8; self.data.len()];
        for y in 0..self.height {
            for x in 0..self.width {
                let s = ((y * self.width + x) * 4) as usize;
                let nx = y;
                let ny = self.width - 1 - x;
                let d = ((ny * nw + nx) * 4) as usize;
                out[d..d + 4].copy_from_slice(&self.data[s..s + 4]);
            }
        }
        Self {
            width: nw,
            height: nh,
            data: out,
        }
    }

    pub fn flip_h(&self) -> Self {
        let mut out = vec![0u8; self.data.len()];
        for y in 0..self.height {
            for x in 0..self.width {
                let s = ((y * self.width + x) * 4) as usize;
                let d = ((y * self.width + (self.width - 1 - x)) * 4) as usize;
                out[d..d + 4].copy_from_slice(&self.data[s..s + 4]);
            }
        }
        Self {
            width: self.width,
            height: self.height,
            data: out,
        }
    }

    pub fn flip_v(&self) -> Self {
        let mut out = vec![0u8; self.data.len()];
        let stride = (self.width * 4) as usize;
        for y in 0..self.height {
            let s = (y as usize) * stride;
            let d = ((self.height - 1 - y) as usize) * stride;
            out[d..d + stride].copy_from_slice(&self.data[s..s + stride]);
        }
        Self {
            width: self.width,
            height: self.height,
            data: out,
        }
    }

    pub fn save_to_path(&self, path: &Path, jpeg_quality: u8) -> Result<(), String> {
        let buf = image::RgbaImage::from_raw(self.width, self.height, self.data.clone())
            .ok_or_else(|| "Invalid image buffer".to_string())?;
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("png")
            .to_lowercase();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match ext.as_str() {
            "jpg" | "jpeg" => {
                // Flatten onto white for JPEG
                let mut rgb = image::RgbImage::new(self.width, self.height);
                for (x, y, p) in buf.enumerate_pixels() {
                    let a = p[3] as u16;
                    let inv = 255 - a;
                    let r = ((p[0] as u16 * a + 255 * inv) / 255) as u8;
                    let g = ((p[1] as u16 * a + 255 * inv) / 255) as u8;
                    let b = ((p[2] as u16 * a + 255 * inv) / 255) as u8;
                    rgb.put_pixel(x, y, image::Rgb([r, g, b]));
                }
                let mut file = std::fs::File::create(path).map_err(|e| e.to_string())?;
                let mut enc =
                    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut file, jpeg_quality);
                enc.encode_image(&rgb).map_err(|e| e.to_string())
            }
            "bmp" => image::DynamicImage::ImageRgba8(buf)
                .save_with_format(path, image::ImageFormat::Bmp)
                .map_err(|e| e.to_string()),
            "webp" => image::DynamicImage::ImageRgba8(buf)
                .save_with_format(path, image::ImageFormat::WebP)
                .map_err(|e| e.to_string()),
            _ => image::DynamicImage::ImageRgba8(buf)
                .save_with_format(path, image::ImageFormat::Png)
                .map_err(|e| e.to_string()),
        }
    }
}

pub fn rgb_to_hsl(r: u8, g: u8, b: u8) -> (u16, u8, u8) {
    let rf = r as f32 / 255.0;
    let gf = g as f32 / 255.0;
    let bf = b as f32 / 255.0;
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let l = (max + min) * 0.5;
    let d = max - min;
    if d.abs() < 1e-6 {
        return (0, 0, (l * 100.0).round() as u8);
    }
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let mut h = if (max - rf).abs() < 1e-6 {
        (gf - bf) / d + if gf < bf { 6.0 } else { 0.0 }
    } else if (max - gf).abs() < 1e-6 {
        (bf - rf) / d + 2.0
    } else {
        (rf - gf) / d + 4.0
    };
    h *= 60.0;
    (
        h.round() as u16 % 360,
        (s * 100.0).round() as u8,
        (l * 100.0).round() as u8,
    )
}

pub fn format_color(r: u8, g: u8, b: u8, fmt: &str) -> String {
    match fmt {
        "RGB" => format!("{}, {}, {}", r, g, b),
        "HSL" => {
            let (h, s, l) = rgb_to_hsl(r, g, b);
            format!("hsl({}, {}%, {}%)", h, s, l)
        }
        _ => format!("#{:02X}{:02X}{:02X}", r, g, b),
    }
}

// ---------------- Font Engine (Pure Rust, CJK + Latin via Windows Fonts) ----------------

pub struct FontEngine {
    regular: Option<Font>,
    bold: Option<Font>,
    mono: Option<Font>,
}

static FONTS: Lazy<FontEngine> = Lazy::new(FontEngine::load);

impl FontEngine {
    fn load_font_file(candidates: &[(&str, u32)]) -> Option<Font> {
        let win_dir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".to_string());
        for (name, idx) in candidates {
            let p = Path::new(&win_dir).join("Fonts").join(name);
            if let Ok(bytes) = std::fs::read(&p) {
                let settings = FontSettings {
                    collection_index: *idx,
                    scale: 40.0,
                    ..FontSettings::default()
                };
                if let Ok(font) = Font::from_bytes(bytes, settings) {
                    return Some(font);
                }
            }
        }
        None
    }

    fn load() -> Self {
        let regular = Self::load_font_file(&[
            ("msyh.ttc", 0),
            ("msyh.ttf", 0),
            ("simhei.ttf", 0),
            ("segoeui.ttf", 0),
            ("arial.ttf", 0),
        ]);
        let bold = Self::load_font_file(&[
            ("msyhbd.ttc", 0),
            ("msyhbd.ttf", 0),
            ("segoeuib.ttf", 0),
            ("arialbd.ttf", 0),
        ]);
        let mono = Self::load_font_file(&[
            ("consola.ttf", 0),
            ("lucon.ttf", 0),
            ("cour.ttf", 0),
            ("msyh.ttc", 0),
        ]);
        Self {
            regular,
            bold,
            mono,
        }
    }

    fn pick(&self, bold: bool, mono: bool) -> Option<&Font> {
        if mono {
            return self.mono.as_ref().or(self.regular.as_ref());
        }
        if bold {
            return self.bold.as_ref().or(self.regular.as_ref());
        }
        self.regular.as_ref()
    }
}

pub fn measure_text(text: &str, px: f32, bold: bool, mono: bool) -> (f32, f32) {
    let Some(font) = FONTS.pick(bold, mono) else {
        return (text.chars().count() as f32 * px * 0.6, px * 1.3);
    };
    let line_h = px * 1.35;
    let mut max_w = 0.0f32;
    let mut lines = 0usize;
    for line in text.split('\n') {
        lines += 1;
        let mut w = 0.0f32;
        for ch in line.chars() {
            if ch == '\r' {
                continue;
            }
            let metrics = font.metrics(ch, px);
            w += metrics.advance_width;
        }
        max_w = max_w.max(w);
    }
    (max_w, (lines.max(1) as f32) * line_h)
}

pub fn wrap_text(text: &str, px: f32, max_width: f32, bold: bool, mono: bool) -> Vec<String> {
    let Some(font) = FONTS.pick(bold, mono) else {
        return text.lines().map(|s| s.to_string()).collect();
    };
    let mut out = Vec::new();
    for raw_line in text.split('\n') {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut current = String::new();
        let mut cur_w = 0.0f32;
        for ch in line.chars() {
            let adv = font.metrics(ch, px).advance_width;
            if !current.is_empty() && cur_w + adv > max_width {
                out.push(current);
                current = String::new();
                cur_w = 0.0;
            }
            current.push(ch);
            cur_w += adv;
        }
        if !current.is_empty() {
            out.push(current);
        }
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

pub fn draw_text(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    text: &str,
    px: f32,
    color: [u8; 4],
    bold: bool,
    mono: bool,
    shadow: bool,
) {
    if shadow {
        draw_text_raw(
            pixmap,
            x + 1.5,
            y + 1.5,
            text,
            px,
            [0, 0, 0, ((color[3] as f32) * 0.65) as u8],
            bold,
            mono,
        );
    }
    draw_text_raw(pixmap, x, y, text, px, color, bold, mono);
}

fn draw_text_raw(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    text: &str,
    px: f32,
    color: [u8; 4],
    bold: bool,
    mono: bool,
) {
    let Some(font) = FONTS.pick(bold, mono) else {
        return;
    };
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let data = pixmap.data_mut();

    let line_h = px * 1.35;
    let ascent = font
        .horizontal_line_metrics(px)
        .map(|m| m.ascent)
        .unwrap_or(px * 0.82);

    let mut cur_y = y;
    for line in text.split('\n') {
        let mut cur_x = x;
        let baseline = cur_y + ascent;
        for ch in line.chars() {
            if ch == '\r' {
                continue;
            }
            let (metrics, bitmap) = font.rasterize(ch, px);
            let gx = (cur_x + metrics.xmin as f32).round() as i32;
            let gy = (baseline - metrics.height as f32 - metrics.ymin as f32).round() as i32;
            for by in 0..metrics.height {
                let py = gy + by as i32;
                if py < 0 || py >= ph {
                    continue;
                }
                for bx in 0..metrics.width {
                    let px_i = gx + bx as i32;
                    if px_i < 0 || px_i >= pw {
                        continue;
                    }
                    let cov = bitmap[by * metrics.width + bx];
                    if cov == 0 {
                        continue;
                    }
                    let sa = ((cov as u32 * color[3] as u32) / 255) as u8;
                    if sa == 0 {
                        continue;
                    }
                    let idx = ((py * pw + px_i) * 4) as usize;
                    blend_premul_pixel(&mut data[idx..idx + 4], color[0], color[1], color[2], sa);
                }
            }
            cur_x += metrics.advance_width;
        }
        cur_y += line_h;
    }
}

#[inline]
pub fn blend_premul_pixel(dst: &mut [u8], sr: u8, sg: u8, sb: u8, sa: u8) {
    if sa == 255 {
        dst[0] = sr;
        dst[1] = sg;
        dst[2] = sb;
        dst[3] = 255;
        return;
    }
    let sa16 = sa as u16;
    let inv = 255 - sa16;
    let pr = (sr as u16 * sa16 + 127) / 255;
    let pg = (sg as u16 * sa16 + 127) / 255;
    let pb = (sb as u16 * sa16 + 127) / 255;
    dst[0] = (pr + (dst[0] as u16 * inv + 127) / 255).min(255) as u8;
    dst[1] = (pg + (dst[1] as u16 * inv + 127) / 255).min(255) as u8;
    dst[2] = (pb + (dst[2] as u16 * inv + 127) / 255).min(255) as u8;
    dst[3] = (sa16 + (dst[3] as u16 * inv + 127) / 255).min(255) as u8;
}

// ---------------- 2D Vector Drawing Helpers ----------------

pub fn make_paint(r: u8, g: u8, b: u8, a: u8) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(r, g, b, a));
    paint.anti_alias = true;
    paint
}

pub fn fill_rect(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, color: [u8; 4]) {
    if let Some(rect) = Rect::from_xywh(x, y, w, h) {
        let paint = make_paint(color[0], color[1], color[2], color[3]);
        pixmap.fill_rect(rect, &paint, Transform::identity(), None);
    }
}

pub fn stroke_rect(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    color: [u8; 4],
    width: f32,
) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let mut pb = PathBuilder::new();
    if let Some(rect) = Rect::from_xywh(x, y, w, h) {
        pb.push_rect(rect);
    }
    if let Some(path) = pb.finish() {
        let paint = make_paint(color[0], color[1], color[2], color[3]);
        let stroke = Stroke {
            width,
            line_join: LineJoin::Miter,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

pub fn build_rounded_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
    let mut pb = PathBuilder::new();
    if r <= 0.5 {
        pb.push_rect(Rect::from_xywh(x, y, w, h)?);
        return pb.finish();
    }
    let k = 0.55228475 * r;
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

pub fn fill_rounded_rect(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    color: [u8; 4],
) {
    if let Some(path) = build_rounded_rect_path(x, y, w, h, r) {
        let paint = make_paint(color[0], color[1], color[2], color[3]);
        pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }
}

pub fn stroke_rounded_rect(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    color: [u8; 4],
    width: f32,
) {
    if let Some(path) = build_rounded_rect_path(x, y, w, h, r) {
        let paint = make_paint(color[0], color[1], color[2], color[3]);
        let stroke = Stroke {
            width,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

pub fn fill_circle(pixmap: &mut Pixmap, cx: f32, cy: f32, radius: f32, color: [u8; 4]) {
    if let Some(path) = PathBuilder::from_circle(cx, cy, radius) {
        let paint = make_paint(color[0], color[1], color[2], color[3]);
        pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }
}

pub fn stroke_circle(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    radius: f32,
    color: [u8; 4],
    width: f32,
) {
    if let Some(path) = PathBuilder::from_circle(cx, cy, radius) {
        let paint = make_paint(color[0], color[1], color[2], color[3]);
        let stroke = Stroke {
            width,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

pub fn draw_line(
    pixmap: &mut Pixmap,
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    color: [u8; 4],
    width: f32,
) {
    let mut pb = PathBuilder::new();
    pb.move_to(x1, y1);
    pb.line_to(x2, y2);
    if let Some(path) = pb.finish() {
        let paint = make_paint(color[0], color[1], color[2], color[3]);
        let stroke = Stroke {
            width,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

/// Snipaste-style tapered filled arrow
pub fn draw_snipaste_arrow(
    pixmap: &mut Pixmap,
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    color: [u8; 4],
    thickness: f32,
) {
    let dx = x2 - x1;
    let dy = y2 - y1;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 2.0 {
        return;
    }
    let ux = dx / len;
    let uy = dy / len;
    let px = -uy;
    let py = ux;

    let head_len = (thickness * 4.2).max(5.0).min(len * 0.55);
    let head_half_w = head_len * 0.48;
    let shaft_neck_half_w = (thickness * 0.72).max(2.0);
    let shaft_tail_half_w = (thickness * 0.25).max(1.0);

    let bx = x2 - ux * head_len;
    let by = y2 - uy * head_len;
    let neck_x = x2 - ux * (head_len * 0.78);
    let neck_y = y2 - uy * (head_len * 0.78);

    let mut pb = PathBuilder::new();
    pb.move_to(x1 + px * shaft_tail_half_w, y1 + py * shaft_tail_half_w);
    pb.line_to(
        neck_x + px * shaft_neck_half_w,
        neck_y + py * shaft_neck_half_w,
    );
    pb.line_to(bx + px * head_half_w, by + py * head_half_w);
    pb.line_to(x2, y2);
    pb.line_to(bx - px * head_half_w, by - py * head_half_w);
    pb.line_to(
        neck_x - px * shaft_neck_half_w,
        neck_y - py * shaft_neck_half_w,
    );
    pb.line_to(x1 - px * shaft_tail_half_w, y1 - py * shaft_tail_half_w);
    pb.close();

    if let Some(path) = pb.finish() {
        let paint = make_paint(color[0], color[1], color[2], color[3]);
        pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }
}

// ---------------- Mosaic & Gaussian Blur Filters ----------------

pub fn apply_mosaic_rect(pixmap: &mut Pixmap, x: i32, y: i32, w: i32, h: i32, block: i32) {
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let x0 = x.clamp(0, pw);
    let y0 = y.clamp(0, ph);
    let x1 = (x + w).clamp(0, pw);
    let y1 = (y + h).clamp(0, ph);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let bs = block.max(3);
    let data = pixmap.data_mut();

    let mut by = y0;
    while by < y1 {
        let by_end = (by + bs).min(y1);
        let mut bx = x0;
        while bx < x1 {
            let bx_end = (bx + bs).min(x1);
            let mut sr = 0u64;
            let mut sg = 0u64;
            let mut sb = 0u64;
            let mut sa = 0u64;
            let mut cnt = 0u64;
            for py in by..by_end {
                for px in bx..bx_end {
                    let i = ((py * pw + px) * 4) as usize;
                    sr += data[i] as u64;
                    sg += data[i + 1] as u64;
                    sb += data[i + 2] as u64;
                    sa += data[i + 3] as u64;
                    cnt += 1;
                }
            }
            if cnt > 0 {
                let r = (sr / cnt) as u8;
                let g = (sg / cnt) as u8;
                let b = (sb / cnt) as u8;
                let a = (sa / cnt) as u8;
                for py in by..by_end {
                    for px in bx..bx_end {
                        let i = ((py * pw + px) * 4) as usize;
                        data[i] = r;
                        data[i + 1] = g;
                        data[i + 2] = b;
                        data[i + 3] = a;
                    }
                }
            }
            bx += bs;
        }
        by += bs;
    }
}

pub fn apply_blur_rect(pixmap: &mut Pixmap, x: i32, y: i32, w: i32, h: i32, radius: i32) {
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let x0 = x.clamp(0, pw);
    let y0 = y.clamp(0, ph);
    let x1 = (x + w).clamp(0, pw);
    let y1 = (y + h).clamp(0, ph);
    let rw = (x1 - x0) as usize;
    let rh = (y1 - y0) as usize;
    if rw < 2 || rh < 2 {
        return;
    }
    let rad = radius.clamp(1, 30) as usize;

    let mut region = vec![0u8; rw * rh * 4];
    {
        let src = pixmap.data();
        for ry in 0..rh {
            let s = (((y0 as usize) + ry) * (pw as usize) + (x0 as usize)) * 4;
            let d = ry * rw * 4;
            region[d..d + rw * 4].copy_from_slice(&src[s..s + rw * 4]);
        }
    }

    let mut tmp = vec![0u8; region.len()];
    // 2-pass separable box blur approximates Gaussian blur smoothly and quickly
    for _ in 0..2 {
        // Horizontal
        for ry in 0..rh {
            for rx in 0..rw {
                let mut sr = 0u32;
                let mut sg = 0u32;
                let mut sb = 0u32;
                let mut sa = 0u32;
                let mut cnt = 0u32;
                let lx0 = rx.saturating_sub(rad);
                let lx1 = (rx + rad).min(rw - 1);
                for kx in lx0..=lx1 {
                    let i = (ry * rw + kx) * 4;
                    sr += region[i] as u32;
                    sg += region[i + 1] as u32;
                    sb += region[i + 2] as u32;
                    sa += region[i + 3] as u32;
                    cnt += 1;
                }
                let d = (ry * rw + rx) * 4;
                tmp[d] = (sr / cnt) as u8;
                tmp[d + 1] = (sg / cnt) as u8;
                tmp[d + 2] = (sb / cnt) as u8;
                tmp[d + 3] = (sa / cnt) as u8;
            }
        }
        // Vertical
        for ry in 0..rh {
            let ly0 = ry.saturating_sub(rad);
            let ly1 = (ry + rad).min(rh - 1);
            for rx in 0..rw {
                let mut sr = 0u32;
                let mut sg = 0u32;
                let mut sb = 0u32;
                let mut sa = 0u32;
                let mut cnt = 0u32;
                for ky in ly0..=ly1 {
                    let i = (ky * rw + rx) * 4;
                    sr += tmp[i] as u32;
                    sg += tmp[i + 1] as u32;
                    sb += tmp[i + 2] as u32;
                    sa += tmp[i + 3] as u32;
                    cnt += 1;
                }
                let d = (ry * rw + rx) * 4;
                region[d] = (sr / cnt) as u8;
                region[d + 1] = (sg / cnt) as u8;
                region[d + 2] = (sb / cnt) as u8;
                region[d + 3] = (sa / cnt) as u8;
            }
        }
    }

    let dst = pixmap.data_mut();
    for ry in 0..rh {
        let d = (((y0 as usize) + ry) * (pw as usize) + (x0 as usize)) * 4;
        let s = ry * rw * 4;
        dst[d..d + rw * 4].copy_from_slice(&region[s..s + rw * 4]);
    }
}

pub fn apply_brush_filter(
    pixmap: &mut Pixmap,
    points: &[(f32, f32)],
    brush_radius: f32,
    is_blur: bool,
    strength: i32,
) {
    if points.is_empty() {
        return;
    }
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let r = brush_radius.max(4.0);
    let mut min_x = f32::MAX;
    let mut min_y = f32::MAX;
    let mut max_x = f32::MIN;
    let mut max_y = f32::MIN;
    for &(x, y) in points {
        min_x = min_x.min(x - r);
        min_y = min_y.min(y - r);
        max_x = max_x.max(x + r);
        max_y = max_y.max(y + r);
    }
    let x0 = (min_x.floor() as i32).clamp(0, pw);
    let y0 = (min_y.floor() as i32).clamp(0, ph);
    let x1 = (max_x.ceil() as i32).clamp(0, pw);
    let y1 = (max_y.ceil() as i32).clamp(0, ph);
    let bw = x1 - x0;
    let bh = y1 - y0;
    if bw <= 1 || bh <= 1 {
        return;
    }

    // Create filtered sub-copy
    let Some(mut sub) = Pixmap::new(bw as u32, bh as u32) else {
        return;
    };
    {
        let src = pixmap.data();
        let dst = sub.data_mut();
        for ry in 0..bh {
            let s = (((y0 + ry) * pw + x0) * 4) as usize;
            let d = (ry * bw * 4) as usize;
            dst[d..d + (bw * 4) as usize].copy_from_slice(&src[s..s + (bw * 4) as usize]);
        }
    }
    if is_blur {
        apply_blur_rect(&mut sub, 0, 0, bw, bh, strength.max(4));
    } else {
        apply_mosaic_rect(&mut sub, 0, 0, bw, bh, strength.max(6));
    }

    // Build stroke mask
    let Some(mut mask) = Pixmap::new(bw as u32, bh as u32) else {
        return;
    };
    let mut pb = PathBuilder::new();
    pb.move_to(points[0].0 - x0 as f32, points[0].1 - y0 as f32);
    if points.len() == 1 {
        pb.line_to(points[0].0 - x0 as f32 + 0.5, points[0].1 - y0 as f32 + 0.5);
    } else {
        for &(px, py) in &points[1..] {
            pb.line_to(px - x0 as f32, py - y0 as f32);
        }
    }
    if let Some(path) = pb.finish() {
        let paint = make_paint(255, 255, 255, 255);
        let stroke = Stroke {
            width: r * 2.0,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        mask.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }

    // Composite filtered pixels using stroke mask
    let dst = pixmap.data_mut();
    let fsrc = sub.data();
    let msrc = mask.data();
    for ry in 0..bh {
        for rx in 0..bw {
            let mi = ((ry * bw + rx) * 4) as usize;
            let ma = msrc[mi + 3];
            if ma == 0 {
                continue;
            }
            let di = (((y0 + ry) * pw + (x0 + rx)) * 4) as usize;
            if ma == 255 {
                dst[di..di + 4].copy_from_slice(&fsrc[mi..mi + 4]);
            } else {
                let a = ma as u16;
                let inv = 255 - a;
                for c in 0..4 {
                    dst[di + c] = ((fsrc[mi + c] as u16 * a + dst[di + c] as u16 * inv) / 255) as u8;
                }
            }
        }
    }
}

// ---------------- Pin Card Renderers (Text & Color Swatch) ----------------

pub fn render_text_card(
    text: &str,
    font_size: f32,
    fg: [u8; 3],
    bg: [u8; 3],
    max_width: u32,
) -> RgbaImage {
    let pad_x = 18.0f32;
    let pad_y = 14.0f32;
    let inner_max_w = (max_width.max(180) as f32) - pad_x * 2.0;
    let lines = wrap_text(text, font_size, inner_max_w, false, false);
    let line_h = font_size * 1.4;
    let mut content_w = 0.0f32;
    for l in &lines {
        let (w, _) = measure_text(l, font_size, false, false);
        content_w = content_w.max(w);
    }
    let card_w = (content_w + pad_x * 2.0)
        .ceil()
        .clamp(120.0, max_width.max(120) as f32) as u32;
    let card_h = ((lines.len() as f32) * line_h + pad_y * 2.0)
        .ceil()
        .clamp(48.0, 1400.0) as u32;

    let mut pm = Pixmap::new(card_w, card_h).unwrap();
    fill_rounded_rect(
        &mut pm,
        0.0,
        0.0,
        card_w as f32,
        card_h as f32,
        6.0,
        [bg[0], bg[1], bg[2], 255],
    );
    stroke_rounded_rect(
        &mut pm,
        0.5,
        0.5,
        card_w as f32 - 1.0,
        card_h as f32 - 1.0,
        6.0,
        [180, 180, 185, 255],
        1.0,
    );
    let mut y = pad_y;
    for l in &lines {
        if y + line_h > card_h as f32 {
            break;
        }
        draw_text(
            &mut pm,
            pad_x,
            y,
            l,
            font_size,
            [fg[0], fg[1], fg[2], 255],
            false,
            false,
            false,
        );
        y += line_h;
    }
    RgbaImage::from_pixmap(&pm)
}

pub fn render_color_card(r: u8, g: u8, b: u8, a: u8, original: &str) -> RgbaImage {
    let w = 240u32;
    let h = 148u32;
    let mut pm = Pixmap::new(w, h).unwrap();
    fill_rounded_rect(&mut pm, 0.0, 0.0, w as f32, h as f32, 8.0, [252, 252, 254, 255]);
    // Checkerboard behind swatch for alpha visibility
    for cy in (8..76).step_by(8) {
        for cx in (8..232).step_by(8) {
            let light = ((cx / 8) + (cy / 8)) % 2 == 0;
            let v = if light { 230 } else { 195 };
            fill_rect(&mut pm, cx as f32, cy as f32, 8.0, 8.0, [v, v, v, 255]);
        }
    }
    fill_rounded_rect(&mut pm, 8.0, 8.0, 224.0, 68.0, 5.0, [r, g, b, a]);
    stroke_rounded_rect(&mut pm, 8.5, 8.5, 223.0, 67.0, 5.0, [0, 0, 0, 50], 1.0);

    let hex = if a == 255 {
        format!("#{:02X}{:02X}{:02X}", r, g, b)
    } else {
        format!("#{:02X}{:02X}{:02X}{:02X}", r, g, b, a)
    };
    let rgb = format!("RGB: {}, {}, {}", r, g, b);
    let (hh, ss, ll) = rgb_to_hsl(r, g, b);
    let hsl = format!("HSL: {}, {}%, {}%", hh, ss, ll);

    draw_text(&mut pm, 12.0, 84.0, &hex, 15.0, [24, 26, 30, 255], true, true, false);
    draw_text(&mut pm, 12.0, 105.0, &rgb, 12.5, [70, 74, 82, 255], false, true, false);
    draw_text(&mut pm, 12.0, 123.0, &hsl, 12.5, [95, 100, 110, 255], false, true, false);
    let _ = original;

    stroke_rounded_rect(
        &mut pm,
        0.5,
        0.5,
        w as f32 - 1.0,
        h as f32 - 1.0,
        8.0,
        [170, 175, 185, 255],
        1.0,
    );
    RgbaImage::from_pixmap(&pm)
}

/// Adds a crisp soft drop shadow around a floating pin image.
/// Returns (shadowed_pixmap, pad_x, pad_y).
pub fn compose_pin_with_shadow(
    content: &Pixmap,
    shadow: bool,
    border_color: Option<[u8; 4]>,
) -> (Pixmap, i32, i32) {
    let cw = content.width();
    let ch = content.height();
    if !shadow {
        let mut out = content.clone();
        if let Some(bc) = border_color {
            stroke_rect(&mut out, 0.5, 0.5, cw as f32 - 1.0, ch as f32 - 1.0, bc, 2.0);
        }
        return (out, 0, 0);
    }

    let pad = 12i32;
    let offset_y = 3i32;
    let total_w = cw + (pad as u32) * 2;
    let total_h = ch + (pad as u32) * 2;
    let mut out = Pixmap::new(total_w, total_h).unwrap();

    // Draw layered soft shadow rects
    for step in (1..=pad).rev() {
        let t = 1.0 - (step as f32 / (pad as f32 + 1.0));
        let alpha = (t * t * 34.0) as u8;
        let sx = (pad - step) as f32;
        let sy = (pad - step + offset_y) as f32;
        let sw = (cw as i32 + step * 2) as f32;
        let sh = (ch as i32 + step * 2) as f32;
        fill_rounded_rect(&mut out, sx, sy, sw, sh, (step as f32) * 0.8, [0, 0, 0, alpha]);
    }

    // Blit content on top
    out.draw_pixmap(
        pad,
        pad,
        content.as_ref(),
        &tiny_skia::PixmapPaint::default(),
        Transform::identity(),
        None,
    );

    if let Some(bc) = border_color {
        stroke_rect(
            &mut out,
            pad as f32 + 0.5,
            pad as f32 + 0.5,
            cw as f32 - 1.0,
            ch as f32 - 1.0,
            bc,
            2.0,
        );
    }

    (out, pad, pad)
}

// ---------------- Win32 Presentation Helpers ----------------

pub fn pixmap_to_bgra(pm: &Pixmap) -> Vec<u8> {
    let src = pm.data();
    let mut out = vec![0u8; src.len()];
    for (s, d) in src.chunks_exact(4).zip(out.chunks_exact_mut(4)) {
        d[0] = s[2];
        d[1] = s[1];
        d[2] = s[0];
        d[3] = s[3];
    }
    out
}

pub fn blit_pixmap_to_hdc(hdc: HDC, dst_x: i32, dst_y: i32, pm: &Pixmap) {
    let w = pm.width() as i32;
    let h = pm.height() as i32;
    let bgra = pixmap_to_bgra(pm);
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    unsafe {
        SetDIBitsToDevice(
            hdc,
            dst_x,
            dst_y,
            w as u32,
            h as u32,
            0,
            0,
            0,
            h as u32,
            bgra.as_ptr() as *const _,
            &bmi,
            DIB_RGB_COLORS,
        );
    }
}

pub fn update_layered_window_pixmap(
    hwnd: HWND,
    screen_x: i32,
    screen_y: i32,
    pm: &Pixmap,
    master_alpha: u8,
) {
    let w = pm.width() as i32;
    let h = pm.height() as i32;
    if w <= 0 || h <= 0 {
        return;
    }
    let bgra = pixmap_to_bgra(pm);
    unsafe {
        let screen_dc = GetDC(HWND(std::ptr::null_mut()));
        let mem_dc = CreateCompatibleDC(screen_dc);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        if let Ok(hbmp) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            if !bits.is_null() {
                std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits as *mut u8, bgra.len());
                let old = SelectObject(mem_dc, hbmp);
                let pt_dst = POINT {
                    x: screen_x,
                    y: screen_y,
                };
                let sz = SIZE { cx: w, cy: h };
                let pt_src = POINT { x: 0, y: 0 };
                let blend = BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    BlendFlags: 0,
                    SourceConstantAlpha: master_alpha,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                };
                let _ = UpdateLayeredWindow(
                    hwnd,
                    screen_dc,
                    Some(&pt_dst),
                    Some(&sz),
                    mem_dc,
                    Some(&pt_src),
                    COLORREF(0),
                    Some(&blend),
                    ULW_ALPHA,
                );
                SelectObject(mem_dc, old);
            }
            let _ = DeleteObject(hbmp);
        }
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(HWND(std::ptr::null_mut()), screen_dc);
    }
}

/// Generates a crisp 32x32 OpenSnipaste icon programmatically (no external .ico required)
pub fn create_app_icon() -> HICON {
    let size = 32u32;
    let mut pm = Pixmap::new(size, size).unwrap();
    // Blue gradient-like rounded badge
    fill_rounded_rect(&mut pm, 1.0, 1.0, 30.0, 30.0, 7.0, [24, 144, 255, 255]);
    fill_rounded_rect(&mut pm, 2.0, 2.0, 28.0, 14.0, 6.0, [64, 175, 255, 110]);
    // Crisp white crop frame + pin dot
    stroke_rounded_rect(&mut pm, 7.0, 7.0, 18.0, 18.0, 2.0, [255, 255, 255, 255], 2.2);
    // Corner accents
    draw_line(&mut pm, 4.0, 10.0, 10.0, 10.0, [255, 255, 255, 255], 2.0);
    draw_line(&mut pm, 10.0, 4.0, 10.0, 10.0, [255, 255, 255, 255], 2.0);
    // Orange-gold pin accent in center
    fill_circle(&mut pm, 16.0, 16.0, 4.2, [255, 210, 60, 255]);
    fill_circle(&mut pm, 16.0, 16.0, 1.8, [255, 255, 255, 255]);

    let bgra = pixmap_to_bgra(&pm);
    unsafe {
        let screen_dc = GetDC(HWND(std::ptr::null_mut()));
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size as i32,
                biHeight: -(size as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let hcolor = CreateDIBSection(screen_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
        if !bits.is_null() {
            std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits as *mut u8, bgra.len());
        }
        let mask_bytes = vec![0u8; ((size * size) / 8) as usize];
        let hmask = CreateBitmap(size as i32, size as i32, 1, 1, Some(mask_bytes.as_ptr() as *const _));
        let info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: hmask,
            hbmColor: hcolor,
        };
        let hicon = CreateIconIndirect(&info).unwrap_or_default();
        let _ = DeleteObject(hcolor);
        let _ = DeleteObject(hmask);
        let _ = ReleaseDC(HWND(std::ptr::null_mut()), screen_dc);
        hicon
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annotation::{AnnotationDoc, AnnotationItem};
    use crate::clipboard::parse_color_string;
    use crate::hotkeys::parse_hotkey;

    #[test]
    fn test_color_parsing_and_formatting() {
        assert_eq!(parse_color_string("#FF8800"), Some((255, 136, 0, 255)));
        assert_eq!(parse_color_string("#0F8"), Some((0, 255, 136, 255)));
        assert_eq!(parse_color_string("rgb(12, 34, 56)"), Some((12, 34, 56, 255)));
        assert_eq!(parse_color_string("rgba(10, 20, 30, 0.5)"), Some((10, 20, 30, 128)));
        assert_eq!(parse_color_string("not a color"), None);
        assert_eq!(format_color(32, 160, 255, "HEX"), "#20A0FF");
        assert_eq!(format_color(32, 160, 255, "RGB"), "32, 160, 255");
    }

    #[test]
    fn test_hotkey_parsing() {
        assert!(parse_hotkey("F1").is_some());
        assert!(parse_hotkey("Shift+F3").is_some());
        assert!(parse_hotkey("Ctrl+Shift+F1").is_some());
        assert!(parse_hotkey("Ctrl+Alt+A").is_some());
        assert!(parse_hotkey("").is_none());
    }

    #[test]
    fn test_image_transforms_and_filters() {
        let img = RgbaImage::new_filled(40, 20, [255, 0, 0, 255]);
        assert_eq!(img.get_pixel(10, 10), [255, 0, 0, 255]);
        let rot = img.rotate90_cw();
        assert_eq!((rot.width, rot.height), (20, 40));
        let rot2 = rot.rotate90_ccw();
        assert_eq!((rot2.width, rot2.height), (40, 20));
        let cropped = img.crop(5, 5, 10, 10);
        assert_eq!((cropped.width, cropped.height), (10, 10));

        let mut pm = img.to_pixmap().unwrap();
        // Verify short toolbar-sized arrows and long arrows never panic on clamp
        draw_snipaste_arrow(&mut pm, 5.0, 15.0, 19.5, 2.5, [255, 255, 255, 255], 2.2);
        draw_snipaste_arrow(&mut pm, 2.0, 2.0, 4.5, 2.0, [255, 0, 0, 255], 3.0);
        draw_snipaste_arrow(&mut pm, 0.0, 0.0, 38.0, 18.0, [0, 255, 0, 255], 4.0);
        apply_mosaic_rect(&mut pm, 0, 0, 40, 20, 8);
        apply_blur_rect(&mut pm, 0, 0, 40, 20, 3);
        let text_card = render_text_card("Hello Snipaste 简体中文测试", 16.0, [20, 20, 20], [255, 255, 240], 400);
        assert!(text_card.width >= 120 && text_card.height >= 48);
        let color_card = render_color_card(32, 160, 255, 255, "#20A0FF");
        assert_eq!((color_card.width, color_card.height), (240, 148));
    }

    #[test]
    fn test_annotation_undo_redo_and_steps() {
        let mut doc = AnnotationDoc::default();
        assert_eq!(doc.next_step_number(), 1);
        doc.push(AnnotationItem::StepNumber {
            x: 50.0,
            y: 50.0,
            number: 1,
            color: [255, 0, 0],
            radius: 14.0,
        });
        assert_eq!(doc.next_step_number(), 2);
        assert_eq!(doc.hit_test(52.0, 48.0), Some(0));
        assert!(doc.undo());
        assert_eq!(doc.items.len(), 0);
        assert!(doc.redo());
        assert_eq!(doc.items.len(), 1);
    }

    #[test]
    fn test_log_size_cap() {
        let p = std::env::temp_dir().join("opensnipaste_test_log_cap.log");
        let _ = std::fs::remove_file(&p);
        for i in 0..40 {
            let line = format!("log entry number {:03}: something happened here\n", i);
            crate::append_log_capped(&p, &line, 300);
            let len = std::fs::metadata(&p).unwrap().len() as usize;
            assert!(len <= 300, "log exceeded cap: {}", len);
        }
        let content = std::fs::read_to_string(&p).unwrap();
        assert!(content.contains("039"), "latest entry must be preserved");
        let _ = std::fs::remove_file(&p);
    }
}

