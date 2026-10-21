//! service_ids.json 登记表与原子写回：稳定 id 的找回、生成与落盘。

use super::parse::new_service_id;
use super::settings::is_reserved_service_id;
use serde_json::{Map, Value};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

fn service_id_registry_path(config_path: &Path) -> PathBuf {
    config_path
        .parent()
        .unwrap_or(Path::new("."))
        .join("service_ids.json")
}

fn load_service_id_registry(config_path: &Path) -> Map<String, Value> {
    let raw = match fs::read_to_string(service_id_registry_path(config_path)) {
        Ok(s) => s,
        Err(_) => return Map::new(),
    };
    match serde_json::from_str::<Value>(&raw) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

fn save_service_id_registry(config_path: &Path, reg: &Map<String, Value>) {
    // 写回格式：两空格缩进、非 ASCII 原样输出（不转义）
    if let Ok(s) = serde_json::to_string_pretty(&Value::Object(reg.clone())) {
        atomic_write_json(&service_id_registry_path(config_path), &s);
    }
}

/// 原子写 JSON：同目录临时文件 → `sync_all` → 备份 `.bak` → `rename`。
///
/// 这两个文件都经不起"写了一半"：`service_ids.json` 是「显示名 → 稳定 id」的唯一找回
/// 依据（损坏后服务会重新生成 id、历史统计归属永久失联，桌面端还会因此拒绝保存配置），
/// `config.json` 更是唯一事实来源。截断式的 `File::create` + `write_all` 在进程于写窗口
/// 内被 kill 时会留下半个 JSON，所以统一走临时文件 + 原子替换。
///
/// 备份与替换失败都只尽力而为：调用方是加载期的惰性写回，不能让它阻塞启动。
/// 返回是否真的完成了替换。
fn atomic_write_json(path: &Path, content: &str) -> bool {
    /// 同进程内的序号：避免并发写回时互相踩掉对方的临时文件
    /// （桌面端同目录也有同名临时文件，所以文件名里带 pid）。
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().unwrap_or(Path::new("."));
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("o2a");
    let tmp = dir.join(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let staged = (|| -> std::io::Result<()> {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(content.as_bytes())?;
        f.sync_all()
    })();
    if staged.is_err() {
        let _ = fs::remove_file(&tmp);
        return false;
    }
    // 备份取的是"替换前的旧内容"
    if let Ok(raw) = fs::read_to_string(path) {
        let _ = fs::write(path.with_extension("json.bak"), raw);
    }
    if fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(&tmp);
        return false;
    }
    true
}

/// 惰性写回：为缺失 id 的服务生成稳定 id 并写回 config.json（对齐 `_ensure_service_ids`）。
///
/// 生成前优先按显示名从登记表（service_ids.json）找回历史 id；写回前备份 config.json.bak。
/// 仅在解析成功且确有缺失（含重复 id）时写一次。
pub fn ensure_service_ids(config_path: &Path, config: &mut Value) {
    let Some(services) = config.get_mut("services").and_then(Value::as_array_mut) else {
        return;
    };
    let mut seen = std::collections::HashSet::new();
    let mut missing = false;
    for svc in services.iter_mut() {
        let Some(obj) = svc.as_object_mut() else {
            continue;
        };
        let sid = obj
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if sid.is_empty() {
            missing = true;
        } else if !seen.insert(sid) {
            missing = true; // 重复 id：保留首个，后续重新生成
        }
    }
    if !missing {
        return;
    }

    let mut reg = load_service_id_registry(config_path);
    let mut reg_changed = false;
    let mut assigned = std::collections::HashSet::new();
    for svc in services.iter_mut() {
        let Some(obj) = svc.as_object_mut() else {
            continue;
        };
        let comment = obj
            .get("comment")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let sid = obj
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if !sid.is_empty() && assigned.insert(sid.clone()) {
            continue;
        }
        // 缺失或重复：优先按显示名从登记表找回同一 id，找不到才重新生成。
        // 登记表里可能存着前端选择键（旧版本把 `__entry__` 当成入口 id 写进去过），
        // 这不是合法 id：找回来等于把 bug 再写一遍，直接跳过、走重新生成。
        let mut new_sid = String::new();
        if !comment.is_empty() {
            if let Some(reg_id) = reg.get(&comment).and_then(Value::as_str) {
                if !reg_id.is_empty()
                    && !is_reserved_service_id(reg_id)
                    && assigned.insert(reg_id.to_string())
                {
                    new_sid = reg_id.to_string();
                }
            }
        }
        if new_sid.is_empty() {
            loop {
                let candidate = new_service_id();
                if assigned.insert(candidate.clone()) {
                    new_sid = candidate;
                    break;
                }
            }
        }
        obj.insert("id".to_string(), Value::String(new_sid.clone()));
        if !comment.is_empty() {
            let reg_same = reg.get(&comment).and_then(Value::as_str) == Some(new_sid.as_str());
            if !reg_same {
                reg.insert(comment, Value::String(new_sid));
                reg_changed = true;
            }
        }
    }
    if reg_changed {
        save_service_id_registry(config_path, &reg);
    }

    // 原子写回（2 空格缩进、非 ASCII 不转义；`.bak` 备份由 atomic_write_json 一并做）
    if let Ok(pretty) = serde_json::to_string_pretty(config) {
        if atomic_write_json(config_path, &pretty) {
            tracing::info!(
                "[config] 已为缺失 id 的服务生成稳定 id 并写回 config.json（备份: {}）",
                config_path.with_extension("json.bak").display()
            );
        }
    }
}
