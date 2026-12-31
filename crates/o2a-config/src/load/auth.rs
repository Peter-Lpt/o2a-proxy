//! auth.json 读取与账号密钥解析（auth.json 优先，回退配置内嵌）。

use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::Path;

/// 从 auth.json 读取账号密钥（对齐 `load_auth`）。
///
/// 格式（键可为账号 id 或 name，兼容 dict {"type","key"} 与纯字符串两形态）；
/// `_` 前缀元键（如 _readme）跳过。文件不存在或解析失败返回空 map。
pub fn load_auth_from(path: &Path) -> HashMap<String, String> {
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(_) => return HashMap::new(),
    };
    let data: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(_) => return HashMap::new(),
    };
    parse_auth(data)
}

pub(super) fn parse_auth(data: Value) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if let Value::Object(obj) = data {
        for (k, v) in obj {
            if k.starts_with('_') {
                continue;
            }
            match v {
                Value::Object(inner) => {
                    let key = inner.get("key").and_then(Value::as_str).unwrap_or("");
                    out.insert(k, key.to_string());
                }
                Value::String(s) => {
                    out.insert(k, s);
                }
                _ => {}
            }
        }
    }
    out
}

/// 解析账号 api_key：auth.json 优先（按 id，再按 name），回退配置内嵌（对齐 `_resolve_api_key`）。
pub fn resolve_api_key(
    auth: &HashMap<String, String>,
    acc_id: &str,
    acc_name: &str,
    embedded: &str,
) -> String {
    if !acc_id.is_empty() {
        if let Some(k) = auth.get(acc_id) {
            if !k.is_empty() {
                return k.clone();
            }
        }
    }
    if !acc_name.is_empty() {
        if let Some(k) = auth.get(acc_name) {
            if !k.is_empty() {
                return k.clone();
            }
        }
    }
    embedded.to_string()
}
