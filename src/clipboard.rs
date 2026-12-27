use crate::render::RgbaImage;
use image::AnimationDecoder;
use std::io::Cursor;
use std::path::PathBuf;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND};
use windows::Win32::Graphics::Gdi::{BITMAPINFOHEADER, BI_RGB};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const CF_HDROP: u32 = 15;
const CF_DIBV5: u32 = 17;

#[derive(Debug, Clone)]
pub enum ClipboardContent {
    Image(RgbaImage),
    AnimatedGif { frames: Vec<(RgbaImage, u32)> },
    Color {
        r: u8,
        g: u8,
        b: u8,
        a: u8,
        original: String,
    },
    Text(String),
    Empty,
}

fn png_clipboard_format() -> u32 {
    let name: Vec<u16> = "PNG\0".encode_utf16().collect();
    unsafe { RegisterClipboardFormatW(PCWSTR(name.as_ptr())) }
}

fn open_clipboard_retry() -> bool {
    for _ in 0..8 {
        unsafe {
            if OpenClipboard(HWND(std::ptr::null_mut())).is_ok() {
                return true;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(12));
    }
    false
}

pub fn copy_text_to_clipboard(text: &str) -> bool {
    if !open_clipboard_retry() {
        return false;
    }
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = wide.len() * 2;
    let ok = unsafe {
        let _ = EmptyClipboard();
        if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, byte_len) {
            let ptr = GlobalLock(hmem);
            if !ptr.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, ptr as *mut u8, byte_len);
                let _ = GlobalUnlock(hmem);
                SetClipboardData(CF_UNICODETEXT, HANDLE(hmem.0)).is_ok()
            } else {
                false
            }
        } else {
            false
        }
    };
    unsafe {
        let _ = CloseClipboard();
    }
    ok
}

pub fn copy_image_to_clipboard(img: &RgbaImage) -> bool {
    if img.width == 0 || img.height == 0 {
        return false;
    }
    if !open_clipboard_retry() {
        return false;
    }

    let ok = unsafe {
        let _ = EmptyClipboard();

        // 1. Write PNG format (preserves alpha transparency for modern apps)
        let mut png_bytes = Vec::new();
        if let Some(dyn_img) =
            image::RgbaImage::from_raw(img.width, img.height, img.data.clone())
        {
            let _ = image::DynamicImage::ImageRgba8(dyn_img)
                .write_to(&mut Cursor::new(&mut png_bytes), image::ImageFormat::Png);
        }
        let png_fmt = png_clipboard_format();
        if png_fmt != 0 && !png_bytes.is_empty() {
            if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, png_bytes.len()) {
                let ptr = GlobalLock(hmem);
                if !ptr.is_null() {
                    std::ptr::copy_nonoverlapping(png_bytes.as_ptr(), ptr as *mut u8, png_bytes.len());
                    let _ = GlobalUnlock(hmem);
                    let _ = SetClipboardData(png_fmt, HANDLE(hmem.0));
                }
            }
        }

        // 2. Write CF_DIB (32-bit bottom-up BGRA) for universal compatibility (WeChat, QQ, Paint, Word)
        let header_size = std::mem::size_of::<BITMAPINFOHEADER>();
        let pixel_bytes = (img.width as usize) * (img.height as usize) * 4;
        let total = header_size + pixel_bytes;

        let dib_ok = if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, total) {
            let ptr = GlobalLock(hmem) as *mut u8;
            if !ptr.is_null() {
                let bih = BITMAPINFOHEADER {
                    biSize: header_size as u32,
                    biWidth: img.width as i32,
                    biHeight: img.height as i32, // bottom-up DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    biSizeImage: pixel_bytes as u32,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                };
                std::ptr::copy_nonoverlapping(
                    &bih as *const BITMAPINFOHEADER as *const u8,
                    ptr,
                    header_size,
                );
                let dst = std::slice::from_raw_parts_mut(ptr.add(header_size), pixel_bytes);
                let w = img.width as usize;
                let h = img.height as usize;
                for y in 0..h {
                    let src_row = (h - 1 - y) * w * 4;
                    let dst_row = y * w * 4;
                    for x in 0..w {
                        let s = src_row + x * 4;
                        let d = dst_row + x * 4;
                        let r = img.data[s];
                        let g = img.data[s + 1];
                        let b = img.data[s + 2];
                        let a = img.data[s + 3];
                        // Composite onto white for apps that ignore alpha in CF_DIB
                        if a == 255 {
                            dst[d] = b;
                            dst[d + 1] = g;
                            dst[d + 2] = r;
                            dst[d + 3] = 255;
                        } else {
                            let inv = 255u16 - a as u16;
                            dst[d] = ((b as u16 * a as u16 + 255 * inv) / 255) as u8;
                            dst[d + 1] = ((g as u16 * a as u16 + 255 * inv) / 255) as u8;
                            dst[d + 2] = ((r as u16 * a as u16 + 255 * inv) / 255) as u8;
                            dst[d + 3] = a;
                        }
                    }
                }
                let _ = GlobalUnlock(hmem);
                SetClipboardData(CF_DIB, HANDLE(hmem.0)).is_ok()
            } else {
                false
            }
        } else {
            false
        };
        dib_ok
    };

    unsafe {
        let _ = CloseClipboard();
    }
    ok
}

pub fn read_clipboard() -> ClipboardContent {
    if !open_clipboard_retry() {
        return ClipboardContent::Empty;
    }

    let content = unsafe { read_clipboard_locked() };

    unsafe {
        let _ = CloseClipboard();
    }
    content
}

unsafe fn read_clipboard_locked() -> ClipboardContent {
    // 1. Try PNG format first (preserves alpha!)
    let png_fmt = png_clipboard_format();
    if png_fmt != 0 && IsClipboardFormatAvailable(png_fmt).is_ok() {
        if let Ok(handle) = GetClipboardData(png_fmt) {
            let hmem = HGLOBAL(handle.0);
            let size = GlobalSize(hmem);
            let ptr = GlobalLock(hmem) as *const u8;
            if !ptr.is_null() && size > 0 {
                let slice = std::slice::from_raw_parts(ptr, size);
                let decoded = image::load_from_memory(slice);
                let _ = GlobalUnlock(hmem);
                if let Ok(dyn_img) = decoded {
                    let rgba = dyn_img.to_rgba8();
                    return ClipboardContent::Image(RgbaImage {
                        width: rgba.width(),
                        height: rgba.height(),
                        data: rgba.into_raw(),
                    });
                }
            }
        }
    }

    // 2. Try CF_DIBV5 or CF_DIB
    for fmt in [CF_DIBV5, CF_DIB] {
        if IsClipboardFormatAvailable(fmt).is_ok() {
            if let Ok(handle) = GetClipboardData(fmt) {
                let hmem = HGLOBAL(handle.0);
                let size = GlobalSize(hmem);
                let ptr = GlobalLock(hmem) as *const u8;
                if !ptr.is_null() && size >= std::mem::size_of::<BITMAPINFOHEADER>() {
                    let slice = std::slice::from_raw_parts(ptr, size);
                    let img = decode_dib(slice);
                    let _ = GlobalUnlock(hmem);
                    if let Some(rgba) = img {
                        return ClipboardContent::Image(rgba);
                    }
                }
            }
        }
    }

    // 3. Try CF_HDROP (copied image files, including animated GIFs!)
    if IsClipboardFormatAvailable(CF_HDROP).is_ok() {
        if let Ok(handle) = GetClipboardData(CF_HDROP) {
            let hdrop = HDROP(handle.0);
            let count = DragQueryFileW(hdrop, 0xFFFFFFFF, None);
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, None);
                if len > 0 {
                    let mut buf = vec![0u16; (len + 1) as usize];
                    DragQueryFileW(hdrop, i, Some(&mut buf));
                    let path_str = String::from_utf16_lossy(&buf[..len as usize]);
                    let path = PathBuf::from(&path_str);
                    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                        let ext_low = ext.to_lowercase();
                        if ext_low == "gif" {
                            if let Some(frames) = load_animated_gif(&path) {
                                if frames.len() > 1 {
                                    return ClipboardContent::AnimatedGif { frames };
                                } else if let Some((first, _)) = frames.into_iter().next() {
                                    return ClipboardContent::Image(first);
                                }
                            }
                        } else if matches!(
                            ext_low.as_str(),
                            "png" | "jpg" | "jpeg" | "bmp" | "webp" | "ico"
                        ) {
                            if let Ok(dyn_img) = image::open(&path) {
                                let rgba = dyn_img.to_rgba8();
                                return ClipboardContent::Image(RgbaImage {
                                    width: rgba.width(),
                                    height: rgba.height(),
                                    data: rgba.into_raw(),
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    // 4. Try CF_UNICODETEXT (check for Color literal first, else plain Text)
    if IsClipboardFormatAvailable(CF_UNICODETEXT).is_ok() {
        if let Ok(handle) = GetClipboardData(CF_UNICODETEXT) {
            let hmem = HGLOBAL(handle.0);
            let ptr = GlobalLock(hmem) as *const u16;
            if !ptr.is_null() {
                let mut len = 0usize;
                while *ptr.add(len) != 0 && len < 1_000_000 {
                    len += 1;
                }
                let slice = std::slice::from_raw_parts(ptr, len);
                let text = String::from_utf16_lossy(slice);
                let _ = GlobalUnlock(hmem);
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    if let Some((r, g, b, a)) = parse_color_string(trimmed) {
                        return ClipboardContent::Color {
                            r,
                            g,
                            b,
                            a,
                            original: trimmed.to_string(),
                        };
                    }
                    return ClipboardContent::Text(text);
                }
            }
        }
    }

    ClipboardContent::Empty
}

fn load_animated_gif(path: &PathBuf) -> Option<Vec<(RgbaImage, u32)>> {
    let file = std::fs::File::open(path).ok()?;
    let decoder = image::codecs::gif::GifDecoder::new(std::io::BufReader::new(file)).ok()?;
    let frames = decoder.into_frames().collect_frames().ok()?;
    let mut out = Vec::with_capacity(frames.len());
    for frame in frames {
        let (num, den) = frame.delay().numer_denom_ms();
        let delay_ms = if den == 0 { 100 } else { (num / den).max(20) };
        let buf = frame.into_buffer();
        out.push((
            RgbaImage {
                width: buf.width(),
                height: buf.height(),
                data: buf.into_raw(),
            },
            delay_ms,
        ));
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn decode_dib(bytes: &[u8]) -> Option<RgbaImage> {
    if bytes.len() < std::mem::size_of::<BITMAPINFOHEADER>() {
        return None;
    }
    let bih = unsafe { std::ptr::read_unaligned(bytes.as_ptr() as *const BITMAPINFOHEADER) };
    let w = bih.biWidth;
    let h_signed = bih.biHeight;
    if w <= 0 || h_signed == 0 {
        return None;
    }
    let w = w as u32;
    let top_down = h_signed < 0;
    let h = h_signed.unsigned_abs();
    let bpp = bih.biBitCount;
    if bpp != 32 && bpp != 24 {
        return None;
    }

    let mut pixel_offset = bih.biSize as usize;
    // BI_BITFIELDS (3) adds 12 bytes of color masks after BITMAPINFOHEADER (size 40)
    if bih.biCompression == 3 && bih.biSize == 40 {
        pixel_offset += 12;
    }
    let stride = (((w as usize) * (bpp as usize) + 31) / 32) * 4;
    if pixel_offset + stride * (h as usize) > bytes.len() {
        return None;
    }

    let mut out = vec![0u8; (w as usize) * (h as usize) * 4];
    let mut any_nonzero_alpha = false;
    for y in 0..(h as usize) {
        let src_y = if top_down { y } else { (h as usize) - 1 - y };
        let src_row = pixel_offset + src_y * stride;
        let dst_row = y * (w as usize) * 4;
        for x in 0..(w as usize) {
            let d = dst_row + x * 4;
            if bpp == 32 {
                let s = src_row + x * 4;
                let b = bytes[s];
                let g = bytes[s + 1];
                let r = bytes[s + 2];
                let a = bytes[s + 3];
                if a != 0 {
                    any_nonzero_alpha = true;
                }
                out[d] = r;
                out[d + 1] = g;
                out[d + 2] = b;
                out[d + 3] = a;
            } else {
                let s = src_row + x * 3;
                out[d] = bytes[s + 2];
                out[d + 1] = bytes[s + 1];
                out[d + 2] = bytes[s];
                out[d + 3] = 255;
                any_nonzero_alpha = true;
            }
        }
    }

    // Many Windows apps write 32-bit DIBs with alpha=0 everywhere; treat as fully opaque
    if bpp == 32 && !any_nonzero_alpha {
        for chunk in out.chunks_exact_mut(4) {
            chunk[3] = 255;
        }
    }

    Some(RgbaImage {
        width: w,
        height: h,
        data: out,
    })
}

/// Parses Snipaste-supported color strings: #RGB, #RRGGBB, #RRGGBBAA, rgb(r,g,b), rgba(r,g,b,a), r,g,b
pub fn parse_color_string(input: &str) -> Option<(u8, u8, u8, u8)> {
    let s = input.trim();
    if let Some(hex) = s.strip_prefix('#') {
        match hex.len() {
            3 => {
                let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
                let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
                let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
                return Some((r, g, b, 255));
            }
            6 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                return Some((r, g, b, 255));
            }
            8 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
                return Some((r, g, b, a));
            }
            _ => return None,
        }
    }
    let low = s.to_lowercase();
    if let Some(inner) = low.strip_prefix("rgb(").and_then(|v| v.strip_suffix(')')) {
        let parts: Vec<&str> = inner.split(',').map(|p| p.trim()).collect();
        if parts.len() == 3 {
            let r = parts[0].parse::<u8>().ok()?;
            let g = parts[1].parse::<u8>().ok()?;
            let b = parts[2].parse::<u8>().ok()?;
            return Some((r, g, b, 255));
        }
    }
    if let Some(inner) = low.strip_prefix("rgba(").and_then(|v| v.strip_suffix(')')) {
        let parts: Vec<&str> = inner.split(',').map(|p| p.trim()).collect();
        if parts.len() == 4 {
            let r = parts[0].parse::<u8>().ok()?;
            let g = parts[1].parse::<u8>().ok()?;
            let b = parts[2].parse::<u8>().ok()?;
            let a = if let Ok(af) = parts[3].parse::<f32>() {
                if af <= 1.0 {
                    (af.clamp(0.0, 1.0) * 255.0).round() as u8
                } else {
                    af.clamp(0.0, 255.0).round() as u8
                }
            } else {
                255
            };
            return Some((r, g, b, a));
        }
    }
    // Plain "255, 128, 0"
    let parts: Vec<&str> = s.split(',').map(|p| p.trim()).collect();
    if parts.len() == 3 {
        if let (Ok(r), Ok(g), Ok(b)) = (
            parts[0].parse::<u8>(),
            parts[1].parse::<u8>(),
            parts[2].parse::<u8>(),
        ) {
            return Some((r, g, b, 255));
        }
    }
    None
}
