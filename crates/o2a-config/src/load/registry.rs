//! service_ids.json 登记表与原子写回：稳定 id 的找回、生成与落盘。

use super::parse::new_service_id;
use super::settings::is_reserved_service_id;
use crate::paths::resolve_auth_path;
use crate::storage::{atomic_write, ConfigStore};
use serde_json::{Map, Value};
use std::fs;
use std::path::{Path, PathBuf};

fn service_id_registry_path(config_path: &Path) -> PathBuf {
    config_path
        .parent()
        .unwrap_or(Path::new("."))
        .join("service_ids.json")
}

fn load_service_id_registry(config_path: &Path) -> Option<Map<String, Value>> {
    let raw = match fs::read_to_string(service_id_registry_path(config_path)) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(Map::new()),
        Err(_) => return None,
    };
    match serde_json::from_str::<Value>(&raw) {
        Ok(Value::Object(m)) if m.values().all(Value::is_string) => Some(m),
        _ => None,
    }
}

fn save_service_id_registry(config_path: &Path, reg: &Map<String, Value>) {
    // 写回格式：两空格缩进、非 ASCII 原样输出（不转义）
    if let Ok(s) = serde_json::to_string_pretty(&Value::Object(reg.clone())) {
        let path = service_id_registry_path(config_path);
        if let Ok(old) = fs::read(&path) {
            if atomic_write(&path.with_extension("json.bak"), &old).is_err() {
                tracing::warn!("[config] 服务登记表备份失败，保留原件");
                return;
            }
        }
        if atomic_write(&path, s.as_bytes()).is_err() {
            tracing::warn!("[config] 服务登记表写回失败");
        }
    }
}

/// 惰性写回：为缺失 id 的服务生成稳定 id 并写回 config.json（对齐 `_ensure_service_ids`）。
///
/// 生成前优先按显示名从登记表（service_ids.json）找回历史 id；写回前备份 config.json.bak。
/// 仅在解析成功且确有缺失（含重复 id）时写一次。
pub fn ensure_service_ids(config_path: &Path, config: &mut Value) {
    let Some(services) = config.get("services").and_then(Value::as_array) else {
        return;
    };
    let mut seen = std::collections::HashSet::new();
    let mut missing = false;
    for svc in services {
        let Some(obj) = svc.as_object() else {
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

    // The parsed value can be stale by the time a migration gets the lock.
    // Only write it back when it still matches the protected on-disk version.
    let pair = ConfigStore::open(config_path, &resolve_auth_path(config_path))
        .and_then(|store| store.read().map(|(cfg, auth)| (store, cfg, auth)));
    let can_write = matches!(&pair, Ok((_, Some(cfg), _)) if cfg == config);
    let Some(services) = config.get_mut("services").and_then(Value::as_array_mut) else {
        return;
    };
    let Some(mut reg) = load_service_id_registry(config_path) else {
        tracing::error!(
            "[config] service_ids.json 无法读取或无效，保留原配置和登记表，请修复后重试"
        );
        return;
    };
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
    if !can_write {
        tracing::warn!("[config] 配置已更新或不可写，跳过本次服务 ID 写回");
        return;
    }
    if let Ok((store, _, auth)) = pair {
        if let Err(error) = store.save_pair(config, auth.as_ref()) {
            tracing::warn!("[config] 服务 ID 写回失败：{error}");
        } else if reg_changed {
            save_service_id_registry(config_path, &reg);
        }
    }
}

#[test]
fn invalid_registry_and_failed_migration_never_overwrite_history() {
    let root = tempfile::tempdir().unwrap();
    let cfg = root.path().join("config.json");
    let registry = root.path().join("service_ids.json");
    let original = serde_json::json!({"services":[{"comment":"old"}]});
    fs::write(&cfg, original.to_string()).unwrap();
    for invalid in ["{", "[]", r#"{"old":false}"#] {
        fs::write(&registry, invalid).unwrap();
        ensure_service_ids(&cfg, &mut original.clone());
        assert_eq!(fs::read_to_string(&registry).unwrap(), invalid);
        assert_eq!(fs::read_to_string(&cfg).unwrap(), original.to_string());
    }
    fs::write(&registry, r#"{"other":"svc-1"}"#).unwrap();
    fs::create_dir(root.path().join("auth.json.bak")).unwrap();
    ensure_service_ids(&cfg, &mut original.clone());
    assert_eq!(
        fs::read_to_string(&registry).unwrap(),
        r#"{"other":"svc-1"}"#
    );
    assert_eq!(fs::read_to_string(&cfg).unwrap(), original.to_string());
}
