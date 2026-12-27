use crate::config::OcrConfig;
use crate::render::RgbaImage;
use std::collections::{HashMap, HashSet};
use std::time::Instant;
use windows::core::HSTRING;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

#[derive(Debug, Clone)]
pub struct OcrWord {
    pub text: String,
    pub w: f32,
    pub h: f32,
    /// Self-consistency confidence in [0.0, 1.0] computed across dual-scale/sharpen passes
    pub confidence: f32,
}

#[derive(Debug, Clone)]
pub struct OcrLine {
    pub text: String,
    pub words: Vec<OcrWord>,
    /// Line-level average stability confidence in [0.0, 1.0]
    pub confidence: f32,
}

#[derive(Debug, Clone)]
pub struct OcrResult {
    pub engine_label: String,
    pub elapsed_ms: u64,
    pub lines: Vec<OcrLine>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OcrFilterLevel {
    Strict,   // Only high-confidence consensus text; aggressively drops unstable/gibberish tokens
    Standard, // Balanced (default): drops low-confidence hallucinations & icon artifacts
    Relaxed,  // Keep full primary pass output with minimal filtering
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OcrLayoutMode {
    Original,
    SmartParagraph,
    SingleLineTight,
    SingleLineSpace,
    CustomSeparator,
    MarkdownBullet,
    MarkdownNumbered,
    TableTsv,
    JsonArray,
}

#[derive(Debug, Clone)]
pub struct OcrLayoutOptions {
    pub filter: OcrFilterLevel,
    pub mode: OcrLayoutMode,
    pub trim_lines: bool,
    pub skip_empty: bool,
    pub deduplicate: bool,
    pub remove_cjk_spaces: bool,
    pub normalize_punctuation: bool,
    pub add_line_numbers: bool,
    pub custom_separator: String,
    pub filter_keyword: String,
}

impl Default for OcrLayoutOptions {
    fn default() -> Self {
        Self {
            filter: OcrFilterLevel::Strict,
            mode: OcrLayoutMode::Original,
            trim_lines: true,
            skip_empty: true,
            deduplicate: false,
            remove_cjk_spaces: true,
            normalize_punctuation: false,
            add_line_numbers: false,
            custom_separator: ", ".to_string(),
            filter_keyword: String::new(),
        }
    }
}

/// Lists available built-in Windows offline OCR language tags (e.g. zh-Hans-CN, en-US)
pub fn available_ocr_languages() -> Vec<(String, String)> {
    let com_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
    let mut out = Vec::new();
    if let Ok(langs) = OcrEngine::AvailableRecognizerLanguages() {
        let count = langs.Size().unwrap_or(0);
        for i in 0..count {
            if let Ok(lang) = langs.GetAt(i) {
                let tag = lang
                    .LanguageTag()
                    .map(|s| s.to_string_lossy())
                    .unwrap_or_default();
                let name = lang
                    .DisplayName()
                    .map(|s| s.to_string_lossy())
                    .unwrap_or_else(|_| tag.clone());
                if !tag.is_empty() {
                    out.push((tag, name));
                }
            }
        }
    }
    if com_ok {
        unsafe {
            CoUninitialize();
        }
    }
    out
}

// ---------------- High-Accuracy Gray8 Preprocessing Pipeline ----------------

/// Converts RGBA screenshot to clean light-background Gray8 buffer:
/// 1. Pure luminance grayscale (eliminates Windows ClearType red/blue subpixel fringing)
/// 2. Auto-detects dark-mode screenshots (dark background + light text) and inverts to dark-on-white
/// 3. Auto-levels contrast stretch so background becomes clean white (255) and strokes become crisp dark
/// 4. High-quality CatmullRom/Lanczos3 upscaling + optional mild unsharp sharpening + white padding
fn preprocess_to_gray8(
    img: &RgbaImage,
    scale_mult: f32,
    sharpen_amount: f32,
    use_lanczos: bool,
) -> (Vec<u8>, u32, u32, f32) {
    let w = img.width as usize;
    let h = img.height as usize;

    // 1. Compute luminance & estimate background brightness from sampled pixels
    let mut gray = vec![0u8; w * h];
    let mut hist = [0u32; 256];
    for i in 0..(w * h) {
        let p = i * 4;
        let r = img.data[p] as u32;
        let g = img.data[p + 1] as u32;
        let b = img.data[p + 2] as u32;
        let y = ((r * 77 + g * 150 + b * 29) >> 8) as u8;
        gray[i] = y;
        hist[y as usize] += 1;
    }

    // Find median & 5th/95th percentiles for dark-mode detection and auto-levels
    let total = (w * h).max(1) as u32;
    let p5_target = total / 20;
    let p50_target = total / 2;
    let p95_target = (total * 19) / 20;
    let mut acc = 0u32;
    let mut p5 = 0u8;
    let mut p50 = 128u8;
    let mut p95 = 255u8;
    let (mut got5, mut got50, mut got95) = (false, false, false);
    for (v, &cnt) in hist.iter().enumerate() {
        acc += cnt;
        if !got5 && acc >= p5_target {
            p5 = v as u8;
            got5 = true;
        }
        if !got50 && acc >= p50_target {
            p50 = v as u8;
            got50 = true;
        }
        if !got95 && acc >= p95_target {
            p95 = v as u8;
            got95 = true;
        }
    }

    // 2. Dark-mode auto-inversion: if median background is dark (< 124), invert to dark-text-on-white!
    let is_dark = p50 < 124;
    if is_dark {
        for v in &mut gray {
            *v = 255u8.saturating_sub(*v);
        }
        let old_p5 = p5;
        p5 = 255 - p95;
        p95 = 255 - old_p5;
    }

    // 3. Auto-levels contrast stretch (preserve antialiasing while making background clean white)
    let lo = p5 as f32;
    let hi = (p95 as f32).max(lo + 24.0);
    let inv_span = 255.0 / (hi - lo);
    for v in &mut gray {
        let stretched = ((*v as f32 - lo) * inv_span).clamp(0.0, 255.0);
        // Mild gamma curve slightly darkens thin strokes while keeping background pure 255
        let norm = stretched / 255.0;
        let boosted = (norm.powf(1.18) * 255.0).clamp(0.0, 255.0);
        *v = boosted.round() as u8;
    }

    // 4. Crisp upscaling (CatmullRom or Lanczos3, never blurry Triangle)
    let base_scale = if img.height < 64 {
        3.0f32
    } else if img.width < 1400 && img.height < 900 {
        2.25f32
    } else {
        1.5f32
    };
    let eff_scale = (base_scale * scale_mult)
        .min(3800.0 / (img.width.max(1) as f32))
        .min(2120.0 / (img.height.max(1) as f32))
        .max(1.0);

    let nw = ((img.width as f32) * eff_scale).round().max(1.0) as u32;
    let nh = ((img.height as f32) * eff_scale).round().max(1.0) as u32;

    let gray_img = image::GrayImage::from_raw(img.width, img.height, gray)
        .unwrap_or_else(|| image::GrayImage::new(img.width.max(1), img.height.max(1)));
    let filter = if use_lanczos {
        image::imageops::FilterType::Lanczos3
    } else {
        image::imageops::FilterType::CatmullRom
    };
    let mut resized = if nw != img.width || nh != img.height {
        image::imageops::resize(&gray_img, nw, nh, filter).into_raw()
    } else {
        gray_img.into_raw()
    };

    // 5. Optional lightweight 3x3 unsharp mask to crisp up small Chinese glyph strokes
    if sharpen_amount > 0.01 && nw >= 3 && nh >= 3 {
        let src = resized.clone();
        let uw = nw as usize;
        let uh = nh as usize;
        for y in 1..(uh - 1) {
            for x in 1..(uw - 1) {
                let c = src[y * uw + x] as f32;
                let avg = (src[(y - 1) * uw + x] as f32
                    + src[(y + 1) * uw + x] as f32
                    + src[y * uw + (x - 1)] as f32
                    + src[y * uw + (x + 1)] as f32)
                    * 0.25;
                let sharp = (c + (c - avg) * sharpen_amount).clamp(0.0, 255.0);
                resized[y * uw + x] = sharp.round() as u8;
            }
        }
    }

    // 6. Add clean pure-white 24px margin padding so edge text is never clipped
    let pad = 24u32;
    let out_w = nw + pad * 2;
    let out_h = nh + pad * 2;
    let mut padded = vec![255u8; (out_w as usize) * (out_h as usize)];
    let src_stride = nw as usize;
    let dst_stride = out_w as usize;
    for y in 0..(nh as usize) {
        let s = y * src_stride;
        let d = (y + pad as usize) * dst_stride + (pad as usize);
        padded[d..d + src_stride].copy_from_slice(&resized[s..s + src_stride]);
    }

    (padded, out_w, out_h, eff_scale)
}

struct RawPassLine {
    text: String,
    words: Vec<(String, f32, f32)>, // (text, orig_w, orig_h)
}

fn run_single_gray8_pass(
    engine: &OcrEngine,
    gray: &[u8],
    w: u32,
    h: u32,
    scale_factor: f32,
) -> Result<Vec<RawPassLine>, String> {
    let writer = DataWriter::new().map_err(|e| e.to_string())?;
    writer.WriteBytes(gray).map_err(|e| e.to_string())?;
    let ibuf = writer.DetachBuffer().map_err(|e| e.to_string())?;

    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &ibuf,
        BitmapPixelFormat::Gray8,
        w as i32,
        h as i32,
    )
    .map_err(|e| format!("创建 Gray8 OCR 位图失败: {}", e))?;

    let ocr_res = engine
        .RecognizeAsync(&bitmap)
        .map_err(|e| format!("调用识别失败: {}", e))?
        .get()
        .map_err(|e| format!("等待识别结果失败: {}", e))?;

    let win_lines = ocr_res.Lines().map_err(|e| e.to_string())?;
    let count = win_lines.Size().unwrap_or(0);
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count {
        if let Ok(line) = win_lines.GetAt(i) {
            let text = line
                .Text()
                .map(|t| t.to_string_lossy())
                .unwrap_or_default();
            let mut words = Vec::new();
            if let Ok(wlist) = line.Words() {
                let wc = wlist.Size().unwrap_or(0);
                for wi in 0..wc {
                    if let Ok(word) = wlist.GetAt(wi) {
                        let wt = word
                            .Text()
                            .map(|t| t.to_string_lossy())
                            .unwrap_or_default();
                        let rc = word.BoundingRect().unwrap_or_default();
                        words.push((wt, rc.Width / scale_factor, rc.Height / scale_factor));
                    }
                }
            }
            out.push(RawPassLine { text, words });
        }
    }
    Ok(out)
}

/// Built-in zero-config lightweight offline OCR with:
/// - Gray8 + auto dark-mode inversion + contrast boost + sharpening
/// - Dual-pass stability consensus scoring (real text stays consistent across scales; gibberish fluctuates!)
pub fn recognize_image(img: &RgbaImage, cfg: &OcrConfig) -> Result<OcrResult, String> {
    if img.width == 0 || img.height == 0 {
        return Err("图片尺寸无效".to_string());
    }
    let t0 = Instant::now();
    let com_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };

    let res = (|| -> Result<OcrResult, String> {
        let engine = if cfg.language_tag != "auto" && !cfg.language_tag.trim().is_empty() {
            let lang = Language::CreateLanguage(&HSTRING::from(cfg.language_tag.trim()))
                .map_err(|e| format!("无效语言代码: {}", e))?;
            OcrEngine::TryCreateFromLanguage(&lang).or_else(|_| create_default_engine())?
        } else {
            create_default_engine()?
        };

        let lang_name = engine
            .RecognizerLanguage()
            .and_then(|l| l.DisplayName())
            .map(|s| s.to_string_lossy())
            .unwrap_or_else(|_| "自动语言".to_string());

        // Pass A (Primary): sharp CatmullRom upscale + mild unsharp mask
        let (gray_a, wa, ha, scale_a) = preprocess_to_gray8(img, 1.0, 0.35, false);
        let lines_a = run_single_gray8_pass(&engine, &gray_a, wa, ha, scale_a)?;

        // Pass B (Consensus verification): alternate scale + Lanczos3 (catches unstable gibberish!)
        let (gray_b, wb, hb, scale_b) = preprocess_to_gray8(img, 0.78, 0.0, true);
        let lines_b = run_single_gray8_pass(&engine, &gray_b, wb, hb, scale_b).unwrap_or_default();

        // Build character & token multiset from Pass B for fast stability verification
        let mut pass_b_tokens: HashSet<String> = HashSet::new();
        let mut pass_b_chars: HashMap<char, usize> = HashMap::new();
        for lb in &lines_b {
            for (wt, _, _) in &lb.words {
                let norm = wt.trim().to_lowercase();
                if !norm.is_empty() {
                    pass_b_tokens.insert(norm);
                }
            }
            for ch in lb.text.chars() {
                if !ch.is_whitespace() {
                    *pass_b_chars.entry(ch.to_ascii_lowercase()).or_insert(0) += 1;
                }
            }
        }
        let has_pass_b = !lines_b.is_empty();

        let mut final_lines = Vec::with_capacity(lines_a.len());
        for la in lines_a {
            let mut scored_words = Vec::with_capacity(la.words.len());
            let mut conf_sum = 0.0f32;
            let mut conf_cnt = 0usize;

            for (wt, ow, oh) in la.words {
                let norm = wt.trim().to_lowercase();
                let conf = if !has_pass_b {
                    0.75
                } else if pass_b_tokens.contains(&norm) {
                    // Exact token match across both passes -> very high confidence!
                    1.0
                } else {
                    // Partial character agreement ratio with Pass B
                    let chars: Vec<char> = norm.chars().filter(|c| !c.is_whitespace()).collect();
                    if chars.is_empty() {
                        0.0
                    } else {
                        let matched = chars
                            .iter()
                            .filter(|c| pass_b_chars.get(c).copied().unwrap_or(0) > 0)
                            .count();
                        let ratio = matched as f32 / chars.len() as f32;
                        // Single-char unstable token gets low confidence (0.25) unless matched!
                        if chars.len() == 1 && matched == 0 {
                            0.15
                        } else {
                            ratio * 0.85
                        }
                    }
                };
                conf_sum += conf;
                conf_cnt += 1;
                scored_words.push(OcrWord {
                    text: wt,
                    w: ow,
                    h: oh,
                    confidence: conf,
                });
            }

            let line_conf = if conf_cnt > 0 {
                conf_sum / (conf_cnt as f32)
            } else {
                0.0
            };

            final_lines.push(OcrLine {
                text: la.text,
                words: scored_words,
                confidence: line_conf,
            });
        }

        Ok(OcrResult {
            engine_label: format!("内置离线 OCR ({} · 双重校验)", lang_name),
            elapsed_ms: t0.elapsed().as_millis() as u64,
            lines: final_lines,
        })
    })();

    if com_ok {
        unsafe {
            CoUninitialize();
        }
    }
    res
}

fn create_default_engine() -> Result<OcrEngine, String> {
    OcrEngine::TryCreateFromUserProfileLanguages().or_else(|_| {
        let langs = OcrEngine::AvailableRecognizerLanguages()
            .map_err(|e| format!("无法获取系统离线 OCR 语言包: {}", e))?;
        let count = langs.Size().unwrap_or(0);
        if count == 0 {
            return Err(
                "当前系统未安装离线 OCR 语言包（可在 Windows 设置 -> 语言 中添加中文/英文语言包）"
                    .to_string(),
            );
        }
        let mut chosen = langs.GetAt(0).map_err(|e| e.to_string())?;
        for i in 0..count {
            if let Ok(lang) = langs.GetAt(i) {
                if let Ok(tag) = lang.LanguageTag() {
                    if tag.to_string_lossy().to_lowercase().starts_with("zh") {
                        chosen = lang;
                        break;
                    }
                }
            }
        }
        OcrEngine::TryCreateFromLanguage(&chosen)
            .map_err(|e| format!("初始化内置 OCR 引擎失败: {}", e))
    })
}

// ---------------- Confidence & Gibberish Filtering Engine ----------------

fn is_common_cjk(ch: char) -> bool {
    let cp = ch as u32;
    (0x4E00..=0x9FA5).contains(&cp)
}

fn is_cjk_or_cjk_punct(ch: char) -> bool {
    is_common_cjk(ch)
        || matches!(
            ch,
            '，' | '。' | '！' | '？' | '：' | '；' | '（' | '）' | '《' | '》' | '【' | '】'
                | '、' | '“' | '”' | '‘' | '’' | '—' | '…' | '·'
        )
}

fn is_common_punct(ch: char) -> bool {
    matches!(
        ch,
        ',' | '.' | '!' | '?' | ':' | ';' | '(' | ')' | '-' | '_' | '/' | '@' | '#' | '%'
            | '+' | '=' | '&' | '*' | '\'' | '"' | '[' | ']' | '{' | '}' | '<' | '>' | '\\'
            | '$' | '￥' | '¥' | '，' | '。' | '！' | '？' | '：' | '；' | '（' | '）'
            | '《' | '》' | '【' | '】' | '、' | '“' | '”' | '‘' | '’' | '—' | '…' | '·'
    )
}

fn is_valid_text_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || is_common_cjk(ch)
}

/// Characters/tokens frequently hallucinated on UI icons, checkboxes, borders, avatars
fn is_known_icon_hallucination_token(token: &str) -> bool {
    matches!(
        token,
        "口" | "丨" | "丿" | "丶" | "乛" | "亅" | "亠" | "亻" | "刂" | "勹" | "匕" | "匚"
            | "厂" | "厶" | "卩" | "廴" | "廾" | "弋" | "彡" | "彳" | "囗" | "冂" | "冖"
            | "凵" | "匸" | "卜" | "讠" | "阝" | "彐" | "丨丨" | "口口" | "曰" | "皿"
            | "|" | "||" | "_" | "__" | "---" | "~" | "^" | "`" | "·" | "•" | "○" | "●"
            | "□" | "■" | "◇" | "◆" | "△" | "▲" | "▽" | "▼" | "►" | "◄" | "×" | "÷"
            | "°" | "±" | "§" | "¤" | "¬" | "¦" | "¨" | "¯" | "´" | "¸" | "º" | "ª"
            | "«" | "»" | "「" | "」" | "『" | "』" | "〔" | "〕" | "〖" | "〗" | "〈" | "〉"
            | "[]" | "()" | "{}" | "<>" | "I|" | "|I" | "l|" | "|l" | "£" | "¢" | "€"
    )
}

fn is_weird_unicode_char(ch: char) -> bool {
    if ch.is_whitespace() || is_valid_text_char(ch) || is_common_punct(ch) {
        return false;
    }
    true
}

fn keep_ocr_word(word: &OcrWord, filter: OcrFilterLevel) -> bool {
    let t = word.text.trim();
    if t.is_empty() {
        return false;
    }
    if filter == OcrFilterLevel::Relaxed {
        return true;
    }

    let char_count = t.chars().count();
    let valid_chars = t.chars().filter(|&c| is_valid_text_char(c)).count();
    let weird_chars = t.chars().filter(|&c| is_weird_unicode_char(c)).count();

    // 1. Dual-pass consistency confidence threshold!
    let min_conf = match filter {
        OcrFilterLevel::Strict => 0.72,
        OcrFilterLevel::Standard => 0.45,
        OcrFilterLevel::Relaxed => 0.0,
    };
    if word.confidence < min_conf {
        return false;
    }

    // 2. Reject weird/garbled Unicode characters
    if weird_chars > 0 {
        if filter == OcrFilterLevel::Strict || (weird_chars * 2 >= char_count) {
            return false;
        }
    }

    // 3. Geometry-based confidence check
    if word.w > 0.0 && word.h > 0.0 {
        let min_h = match filter {
            OcrFilterLevel::Strict => 8.5,
            OcrFilterLevel::Standard => 6.0,
            OcrFilterLevel::Relaxed => 0.0,
        };
        if word.h < min_h {
            return false;
        }
        if char_count == 1 && !matches!(t, "一" | "I" | "l" | "1" | "-") {
            let aspect = word.w / word.h.max(1.0);
            if aspect > 4.0 || aspect < 0.16 {
                return false;
            }
        }
        if valid_chars == 0 && word.w < 7.0 && word.h < 9.0 {
            return false;
        }
    }

    // 4. Reject known icon/border hallucination tokens (unless 100% consistent in Standard mode & multi-char)
    if is_known_icon_hallucination_token(t) {
        return false;
    }

    // 5. In Strict mode, drop isolated pure-punctuation tokens
    if filter == OcrFilterLevel::Strict && valid_chars == 0 {
        return false;
    }

    true
}

fn filter_line_text(line: &OcrLine, filter: OcrFilterLevel) -> Option<String> {
    if filter == OcrFilterLevel::Relaxed {
        return Some(line.text.clone());
    }

    // Line-level dual-pass stability gate
    let min_line_conf = match filter {
        OcrFilterLevel::Strict => 0.65,
        OcrFilterLevel::Standard => 0.35,
        OcrFilterLevel::Relaxed => 0.0,
    };
    if !line.words.is_empty() && line.confidence < min_line_conf {
        return None;
    }

    let reconstructed = if !line.words.is_empty() {
        let mut kept: Vec<&OcrWord> = line
            .words
            .iter()
            .filter(|w| keep_ocr_word(w, filter))
            .collect();

        // Trim leading/trailing isolated symbol/icon artifacts
        while let Some(first) = kept.first() {
            let ft = first.text.trim();
            let has_valid = ft.chars().any(is_valid_text_char);
            if !has_valid && ft.chars().count() <= 2 && kept.len() > 1 {
                kept.remove(0);
            } else {
                break;
            }
        }
        while let Some(last) = kept.last() {
            let lt = last.text.trim();
            let has_valid = lt.chars().any(is_valid_text_char);
            let keep_end_punct = matches!(
                lt,
                "." | "。" | "!" | "！" | "?" | "？" | ")" | "）" | "]" | "】" | "%" | "\"" | "”"
            );
            if !has_valid && !keep_end_punct && lt.chars().count() <= 2 && kept.len() > 1 {
                kept.pop();
            } else {
                break;
            }
        }

        if kept.is_empty() {
            return None;
        }

        let mut s = String::new();
        for (i, w) in kept.iter().enumerate() {
            let wt = w.text.trim();
            if wt.is_empty() {
                continue;
            }
            if i > 0 && !s.is_empty() {
                let prev_c = s.chars().last().unwrap_or(' ');
                let cur_c = wt.chars().next().unwrap_or(' ');
                if !(is_cjk_or_cjk_punct(prev_c) && is_cjk_or_cjk_punct(cur_c)) {
                    s.push(' ');
                }
            }
            s.push_str(wt);
        }
        s
    } else {
        line.text
            .chars()
            .filter(|&c| !is_weird_unicode_char(c))
            .collect::<String>()
    };

    let trimmed = reconstructed.trim();
    if trimmed.is_empty() {
        return None;
    }

    let non_ws: Vec<char> = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    if non_ws.is_empty() {
        return None;
    }
    let valid_cnt = non_ws.iter().filter(|&&c| is_valid_text_char(c)).count();
    let weird_cnt = non_ws.iter().filter(|&&c| is_weird_unicode_char(c)).count();

    if valid_cnt == 0 {
        return None;
    }

    let valid_ratio = valid_cnt as f32 / non_ws.len() as f32;
    let weird_ratio = weird_cnt as f32 / non_ws.len() as f32;

    match filter {
        OcrFilterLevel::Strict => {
            if line.confidence < min_line_conf {
                return None;
            }
            if weird_cnt > 0 || valid_ratio < 0.65 {
                return None;
            }
            if non_ws.len() == 1
                && (is_known_icon_hallucination_token(trimmed)
                    || (!non_ws[0].is_ascii_digit() && !is_common_cjk(non_ws[0])))
            {
                return None;
            }
            if non_ws.len() == 2 && valid_cnt < 2 {
                return None;
            }
        }
        OcrFilterLevel::Standard => {
            if weird_ratio > 0.12 || valid_ratio < 0.48 {
                return None;
            }
            if non_ws.len() == 1 && is_known_icon_hallucination_token(trimmed) {
                return None;
            }
        }
        OcrFilterLevel::Relaxed => {}
    }

    Some(trimmed.to_string())
}

// ---------------- Composable Layout & Arrangement Engine ----------------

fn strip_spaces_between_cjk(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    for i in 0..chars.len() {
        let c = chars[i];
        if c == ' ' && i > 0 && i + 1 < chars.len() {
            let prev = chars[i - 1];
            let next = chars[i + 1];
            if is_cjk_or_cjk_punct(prev) && is_cjk_or_cjk_punct(next) {
                continue;
            }
        }
        out.push(c);
    }
    out
}

fn normalize_punct(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '，' => ',',
            '。' => '.',
            '；' => ';',
            '：' => ':',
            '！' => '!',
            '？' => '?',
            '（' => '(',
            '）' => ')',
            '“' | '”' => '"',
            '‘' | '’' => '\'',
            '【' => '[',
            '】' => ']',
            '　' => ' ',
            other => other,
        })
        .collect()
}

pub fn format_ocr_lines(lines: &[OcrLine], opts: &OcrLayoutOptions) -> String {
    let kw = opts.filter_keyword.trim().to_lowercase();
    let mut items: Vec<String> = Vec::new();
    let mut seen = HashSet::new();

    for l in lines {
        let Some(mut s) = filter_line_text(l, opts.filter) else {
            continue;
        };
        if opts.remove_cjk_spaces {
            s = strip_spaces_between_cjk(&s);
        }
        if opts.normalize_punctuation {
            s = normalize_punct(&s);
        }
        if opts.trim_lines {
            s = s.trim().to_string();
        }
        if opts.skip_empty && s.is_empty() {
            continue;
        }
        if !kw.is_empty() && !s.to_lowercase().contains(&kw) {
            continue;
        }
        if opts.deduplicate && !seen.insert(s.clone()) {
            continue;
        }
        items.push(s);
    }

    if opts.add_line_numbers
        && !matches!(
            opts.mode,
            OcrLayoutMode::MarkdownNumbered | OcrLayoutMode::JsonArray
        )
    {
        items = items
            .into_iter()
            .enumerate()
            .map(|(i, s)| format!("{}. {}", i + 1, s))
            .collect();
    }

    match opts.mode {
        OcrLayoutMode::Original => items.join("\n"),
        OcrLayoutMode::SmartParagraph => {
            let mut out = String::new();
            for (i, line) in items.iter().enumerate() {
                if i == 0 {
                    out.push_str(line);
                    continue;
                }
                let prev = &items[i - 1];
                let prev_ends_sentence = prev.ends_with(|c| {
                    matches!(c, '。' | '！' | '？' | '.' | '!' | '?' | '：' | ':' | '；' | ';')
                });
                if prev.is_empty() || line.is_empty() || prev_ends_sentence {
                    out.push('\n');
                    out.push_str(line);
                } else {
                    let prev_last = prev.chars().last().unwrap_or(' ');
                    let cur_first = line.chars().next().unwrap_or(' ');
                    if is_cjk_or_cjk_punct(prev_last) || is_cjk_or_cjk_punct(cur_first) {
                        out.push_str(line);
                    } else {
                        out.push(' ');
                        out.push_str(line);
                    }
                }
            }
            out
        }
        OcrLayoutMode::SingleLineTight => items.join(""),
        OcrLayoutMode::SingleLineSpace => items.join(" "),
        OcrLayoutMode::CustomSeparator => {
            let sep = opts
                .custom_separator
                .replace("\\n", "\n")
                .replace("\\t", "\t");
            items.join(&sep)
        }
        OcrLayoutMode::MarkdownBullet => items
            .into_iter()
            .map(|s| format!("- {}", s))
            .collect::<Vec<_>>()
            .join("\n"),
        OcrLayoutMode::MarkdownNumbered => items
            .into_iter()
            .enumerate()
            .map(|(i, s)| format!("{}. {}", i + 1, s))
            .collect::<Vec<_>>()
            .join("\n"),
        OcrLayoutMode::TableTsv => items
            .into_iter()
            .map(|s| s.split_whitespace().collect::<Vec<_>>().join("\t"))
            .collect::<Vec<_>>()
            .join("\n"),
        OcrLayoutMode::JsonArray => {
            serde_json::to_string_pretty(&items).unwrap_or_else(|_| "[]".to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::render_text_card;

    #[test]
    fn test_ocr_layout_and_gibberish_filter() {
        let lines = vec![
            OcrLine {
                text: " 你 好 世界 ".to_string(),
                words: vec![],
                confidence: 1.0,
            },
            OcrLine {
                text: "口 | ~ ^ ■".to_string(),
                words: vec![],
                confidence: 0.2,
            },
            OcrLine {
                text: "Rust 真强。".to_string(),
                words: vec![],
                confidence: 1.0,
            },
            OcrLine {
                text: "第二段".to_string(),
                words: vec![],
                confidence: 1.0,
            },
        ];

        let mut opts = OcrLayoutOptions::default();
        opts.mode = OcrLayoutMode::SmartParagraph;
        assert_eq!(format_ocr_lines(&lines, &opts), "你好世界Rust 真强。\n第二段");

        opts.mode = OcrLayoutMode::SingleLineTight;
        assert_eq!(format_ocr_lines(&lines, &opts), "你好世界Rust 真强。第二段");

        opts.mode = OcrLayoutMode::CustomSeparator;
        opts.custom_separator = " | ".to_string();
        assert_eq!(format_ocr_lines(&lines, &opts), "你好世界 | Rust 真强。 | 第二段");

        opts.mode = OcrLayoutMode::JsonArray;
        let js = format_ocr_lines(&lines, &opts);
        assert!(js.contains("你好世界") && !js.contains("■"));
    }

    #[test]
    fn test_builtin_offline_ocr_light_and_dark_mode() {
        // Light mode
        let light = render_text_card(
            "Hello OpenSnipaste 2026\n中文离线识别测试",
            22.0,
            [20, 20, 20],
            [255, 255, 255],
            640,
        );
        let r_light = recognize_image(&light, &OcrConfig::default()).unwrap();
        let t_light = format_ocr_lines(&r_light.lines, &OcrLayoutOptions::default());
        println!("LIGHT OCR ({}ms): {}", r_light.elapsed_ms, t_light);
        assert!(t_light.contains("2026") && t_light.contains("测试"));

        // Dark mode (light text on #1E2026 dark background!)
        let dark = render_text_card(
            "OpenSnipaste 设置：保留最近20张历史截图\nError 404: Connection timeout (127.0.0.1)",
            16.0,
            [225, 228, 235],
            [30, 32, 38],
            640,
        );
        let r_dark = recognize_image(&dark, &OcrConfig::default()).unwrap();
        let t_dark = format_ocr_lines(&r_dark.lines, &OcrLayoutOptions::default());
        println!("DARK OCR ({}ms): {}", r_dark.elapsed_ms, t_dark);
        assert!(
            t_dark.contains("20") && (t_dark.contains("截图") || t_dark.contains("历史")),
            "Dark mode OCR unexpectedly poor: {}",
            t_dark
        );
    }
}
