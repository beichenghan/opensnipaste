use crate::config::AppConfig;
use crate::render::RgbaImage;
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Mutex;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryRecord {
    pub id: u64,
    pub timestamp: String,
    pub width: u32,
    pub height: u32,
    pub action: String, // "复制" | "贴图" | "保存" | "OCR"
    pub file_name: String,
}

#[derive(Debug, Clone)]
pub struct HistoryThumbnail {
    pub record: HistoryRecord,
    pub thumb_w: u32,
    pub thumb_h: u32,
    pub thumb_rgba: Vec<u8>,
}

struct HistoryStore {
    records: Vec<HistoryRecord>, // newest first
    loaded: bool,
}

static HISTORY: Lazy<Mutex<HistoryStore>> = Lazy::new(|| {
    Mutex::new(HistoryStore {
        records: Vec::new(),
        loaded: false,
    })
});

pub fn history_dir() -> PathBuf {
    AppConfig::config_path()
        .parent()
        .map(|d| d.join("history"))
        .unwrap_or_else(|| PathBuf::from("history"))
}

fn index_path() -> PathBuf {
    history_dir().join("index.json")
}

fn ensure_loaded_locked(store: &mut HistoryStore) {
    if store.loaded {
        return;
    }
    store.loaded = true;
    let idx_p = index_path();
    let dir = history_dir();
    if let Ok(raw) = std::fs::read_to_string(&idx_p) {
        if let Ok(mut list) = serde_json::from_str::<Vec<HistoryRecord>>(&raw) {
            list.retain(|r| dir.join(&r.file_name).exists());
            store.records = list;
        }
    }
}

fn save_index_locked(store: &HistoryStore) {
    let dir = history_dir();
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(json) = serde_json::to_string_pretty(&store.records) {
        let _ = std::fs::write(index_path(), json);
    }
}

/// Records a completed screenshot and enforces the max history cap (default 20),
/// pruning oldest PNG files from disk automatically.
pub fn record_screenshot(img: &RgbaImage, action: &str, max_items: usize) {
    if img.width == 0 || img.height == 0 {
        return;
    }
    let cap = max_items.clamp(1, 100);
    let dir = history_dir();
    let _ = std::fs::create_dir_all(&dir);

    let now = chrono::Local::now();
    let id = now.timestamp_millis() as u64;
    let file_name = format!("snip_{}_{}.png", now.format("%Y%m%d_%H%M%S"), id % 10000);
    let file_path = dir.join(&file_name);

    if img.save_to_path(&file_path, 92).is_err() {
        return;
    }

    let rec = HistoryRecord {
        id,
        timestamp: now.format("%Y-%m-%d %H:%M:%S").to_string(),
        width: img.width,
        height: img.height,
        action: action.to_string(),
        file_name,
    };

    if let Ok(mut store) = HISTORY.lock() {
        ensure_loaded_locked(&mut store);
        store.records.insert(0, rec);
        while store.records.len() > cap {
            if let Some(old) = store.records.pop() {
                let _ = std::fs::remove_file(dir.join(&old.file_name));
            }
        }
        save_index_locked(&store);
    }
}

pub fn list_history_thumbnails() -> Vec<HistoryThumbnail> {
    let records = {
        let Ok(mut store) = HISTORY.lock() else {
            return Vec::new();
        };
        ensure_loaded_locked(&mut store);
        store.records.clone()
    };

    let dir = history_dir();
    let mut out = Vec::with_capacity(records.len());
    for rec in records {
        let path = dir.join(&rec.file_name);
        if let Ok(dyn_img) = image::open(&path) {
            let thumb = dyn_img.thumbnail(220, 140).to_rgba8();
            out.push(HistoryThumbnail {
                record: rec,
                thumb_w: thumb.width(),
                thumb_h: thumb.height(),
                thumb_rgba: thumb.into_raw(),
            });
        }
    }
    out
}

pub fn load_history_image(id: u64) -> Option<RgbaImage> {
    let file_name = {
        let Ok(mut store) = HISTORY.lock() else {
            return None;
        };
        ensure_loaded_locked(&mut store);
        store
            .records
            .iter()
            .find(|r| r.id == id)
            .map(|r| r.file_name.clone())
    }?;
    let path = history_dir().join(file_name);
    let dyn_img = image::open(&path).ok()?;
    let rgba = dyn_img.to_rgba8();
    Some(RgbaImage {
        width: rgba.width(),
        height: rgba.height(),
        data: rgba.into_raw(),
    })
}

pub fn delete_history_item(id: u64) {
    let dir = history_dir();
    if let Ok(mut store) = HISTORY.lock() {
        ensure_loaded_locked(&mut store);
        if let Some(pos) = store.records.iter().position(|r| r.id == id) {
            let removed = store.records.remove(pos);
            let _ = std::fs::remove_file(dir.join(&removed.file_name));
            save_index_locked(&store);
        }
    }
}

pub fn clear_all_history() {
    let dir = history_dir();
    if let Ok(mut store) = HISTORY.lock() {
        ensure_loaded_locked(&mut store);
        for rec in store.records.drain(..) {
            let _ = std::fs::remove_file(dir.join(&rec.file_name));
        }
        save_index_locked(&store);
    }
}

pub fn enforce_history_cap(max_items: usize) {
    let cap = max_items.clamp(1, 100);
    let dir = history_dir();
    if let Ok(mut store) = HISTORY.lock() {
        ensure_loaded_locked(&mut store);
        let mut changed = false;
        while store.records.len() > cap {
            if let Some(old) = store.records.pop() {
                let _ = std::fs::remove_file(dir.join(&old.file_name));
                changed = true;
            }
        }
        if changed {
            save_index_locked(&store);
        }
    }
}
