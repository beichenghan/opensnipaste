use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use windows::core::PCWSTR;
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    KEY_SET_VALUE, REG_SZ,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub general: GeneralConfig,
    pub hotkeys: HotkeyConfig,
    pub snip: SnipConfig,
    pub output: OutputConfig,
    pub paste: PasteConfig,
    pub ocr: OcrConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OcrConfig {
    pub language_tag: String, // "auto" | "zh-Hans-CN" | "en-US" | etc.
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    pub start_with_windows: bool,
    pub language: String, // "zh-CN" | "en-US"
    pub theme_mode: String, // "dark" | "light"
    pub max_snip_history: usize,
    pub theme_accent: [u8; 3],
    pub tray_left_click: String, // "snip" | "paste" | "toggle_pins"
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeyConfig {
    pub override_other_apps: bool,
    pub snip: String,
    pub paste: String,
    pub hide_show_pins: String,
    pub snip_and_copy: String,
    pub delayed_snip: String,
    pub toggle_click_through: String,
    pub repeat_last_snip: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SnipConfig {
    pub auto_detect_windows: bool,
    pub auto_detect_ui_elements: bool,
    pub capture_cursor: bool,
    pub mask_opacity: u8,
    pub border_color: [u8; 3],
    pub border_width: f32,
    pub show_magnifier: bool,
    pub color_format: String, // "HEX" | "RGB" | "HSL"
    pub delayed_snip_seconds: u32,
    pub double_click_action: String, // "copy" | "pin" | "save"
    pub show_size_info: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputConfig {
    pub quick_save_dir: String,
    pub quick_save_pattern: String,
    pub default_format: String, // "png" | "jpg" | "bmp" | "webp"
    pub jpeg_quality: u8,
    pub auto_copy_on_save: bool,
    pub auto_save_on_copy: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PasteConfig {
    pub default_opacity: f32,
    pub show_shadow: bool,
    pub smooth_scaling: bool,
    pub double_click_action: String, // "close" | "thumbnail" | "copy" | "none"
    pub middle_click_action: String, // "close" | "thumbnail" | "none"
    pub thumbnail_size: u32,
    pub text_font_size: f32,
    pub text_fg_color: [u8; 3],
    pub text_bg_color: [u8; 3],
    pub text_max_width: u32,
    pub snap_to_edges: bool,
    pub groups: Vec<String>,
    pub active_group: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            general: GeneralConfig::default(),
            hotkeys: HotkeyConfig::default(),
            snip: SnipConfig::default(),
            output: OutputConfig::default(),
            paste: PasteConfig::default(),
            ocr: OcrConfig::default(),
        }
    }
}

impl Default for OcrConfig {
    fn default() -> Self {
        Self {
            language_tag: "auto".to_string(),
        }
    }
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            start_with_windows: false,
            language: "zh-CN".to_string(),
            theme_mode: "dark".to_string(),
            max_snip_history: 20,
            theme_accent: [32, 160, 255],
            tray_left_click: "snip".to_string(),
        }
    }
}

impl Default for HotkeyConfig {
    fn default() -> Self {
        Self {
            override_other_apps: true,
            snip: "F1".to_string(),
            paste: "F3".to_string(),
            hide_show_pins: "Shift+F3".to_string(),
            snip_and_copy: "Shift+F1".to_string(),
            delayed_snip: "Ctrl+F1".to_string(),
            toggle_click_through: "F4".to_string(),
            repeat_last_snip: "Ctrl+Shift+F1".to_string(),
        }
    }
}

impl Default for SnipConfig {
    fn default() -> Self {
        Self {
            auto_detect_windows: true,
            auto_detect_ui_elements: true,
            capture_cursor: false,
            mask_opacity: 130,
            border_color: [32, 160, 255],
            border_width: 2.0,
            show_magnifier: true,
            color_format: "HEX".to_string(),
            delayed_snip_seconds: 3,
            double_click_action: "copy".to_string(),
            show_size_info: true,
        }
    }
}

impl Default for OutputConfig {
    fn default() -> Self {
        let default_dir = std::env::var("USERPROFILE")
            .map(|p| PathBuf::from(p).join("Pictures").join("OpenSnipaste"))
            .unwrap_or_else(|_| PathBuf::from("OpenSnipaste_Saves"));
        Self {
            quick_save_dir: default_dir.to_string_lossy().to_string(),
            quick_save_pattern: "Snipaste_%Y-%m-%d_%H-%M-%S".to_string(),
            default_format: "png".to_string(),
            jpeg_quality: 92,
            auto_copy_on_save: false,
            auto_save_on_copy: false,
        }
    }
}

impl Default for PasteConfig {
    fn default() -> Self {
        Self {
            default_opacity: 1.0,
            show_shadow: true,
            smooth_scaling: true,
            double_click_action: "close".to_string(),
            middle_click_action: "close".to_string(),
            thumbnail_size: 120,
            text_font_size: 18.0,
            text_fg_color: [28, 30, 34],
            text_bg_color: [255, 253, 245],
            text_max_width: 640,
            snap_to_edges: true,
            groups: vec!["默认分组".to_string(), "参考资料".to_string(), "临时".to_string()],
            active_group: "默认分组".to_string(),
        }
    }
}

impl AppConfig {
    pub fn config_path() -> PathBuf {
        // Portable mode: prefer config.toml beside exe if writable, else APPDATA
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let candidate = dir.join("config.toml");
                if candidate.exists() {
                    return candidate;
                }
                if std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&candidate)
                    .is_ok()
                {
                    let _ = std::fs::remove_file(&candidate);
                    return candidate;
                }
            }
        }
        let appdata = std::env::var("APPDATA").unwrap_or_else(|_| ".".to_string());
        PathBuf::from(appdata).join("OpenSnipaste").join("config.toml")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        if let Ok(content) = std::fs::read_to_string(&path) {
            if let Ok(cfg) = toml::from_str::<AppConfig>(&content) {
                return cfg;
            }
        }
        let cfg = Self::default();
        let _ = cfg.save();
        cfg
    }

    pub fn save(&self) -> Result<(), String> {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let serialized = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(&path, serialized).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn is_zh(&self) -> bool {
        self.general.language.starts_with("zh")
    }

    pub fn quick_save_path(&self) -> PathBuf {
        let dir = PathBuf::from(&self.output.quick_save_dir);
        let _ = std::fs::create_dir_all(&dir);
        let stem = chrono::Local::now()
            .format(&self.output.quick_save_pattern)
            .to_string();
        let ext = match self.output.default_format.to_lowercase().as_str() {
            "jpg" | "jpeg" => "jpg",
            "bmp" => "bmp",
            "webp" => "webp",
            _ => "png",
        };
        let mut candidate = dir.join(format!("{}.{}", stem, ext));
        let mut idx = 1u32;
        while candidate.exists() {
            candidate = dir.join(format!("{}_{}.{}", stem, idx, ext));
            idx += 1;
        }
        candidate
    }
}

pub fn set_start_with_windows(enable: bool) -> Result<(), String> {
    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Run\0"
        .encode_utf16()
        .collect();
    let value_name: Vec<u16> = "OpenSnipaste\0".encode_utf16().collect();
    unsafe {
        let mut hkey = HKEY::default();
        let res = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        );
        if res.is_err() {
            return Err(format!("Failed to open Run registry key: {:?}", res));
        }
        let result = if enable {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let cmd = format!("\"{}\"\0", exe.to_string_lossy());
            let wide: Vec<u16> = cmd.encode_utf16().collect();
            let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
            RegSetValueExW(hkey, PCWSTR(value_name.as_ptr()), 0, REG_SZ, Some(bytes))
        } else {
            RegDeleteValueW(hkey, PCWSTR(value_name.as_ptr()))
        };
        let _ = RegCloseKey(hkey);
        if enable && result.is_err() {
            return Err(format!("Failed to set autostart value: {:?}", result));
        }
    }
    Ok(())
}

pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
