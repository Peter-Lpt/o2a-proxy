//! A pause marker lives outside the source index. Clearing the index cannot
//! accidentally enable collection, even after a crash or in another instance.
use super::{adapter, ADAPTERS};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

pub(super) type Paused = BTreeMap<&'static str, Value>;

pub(super) fn lock(root: &Path) -> Result<fs::File, String> {
    fs::create_dir_all(root).map_err(|_| "无法创建本地索引目录")?;
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(".collection.lock"))
        .map_err(|_| "无法打开索引锁")?;
    file.lock().map_err(|_| "无法锁定索引目录")?;
    Ok(file)
}

fn marker(root: &Path, kind: &str) -> PathBuf {
    root.join(format!("{kind}.paused"))
}

pub(super) fn paused(root: &Path, kind: &str) -> Result<bool, String> {
    adapter(kind).ok_or("未知来源")?;
    marker(root, kind)
        .try_exists()
        .map_err(|_| "无法确认采集设置，已停止读取".into())
}

pub(super) fn load(root: &Path) -> Result<Paused, String> {
    let mut rows = Paused::new();
    for a in ADAPTERS {
        if paused(root, a.kind)? {
            let mut row: Value = fs::read(marker(root, a.kind))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .filter(|r| r["days"].is_object())
                .unwrap_or_else(|| json!({"days":{}, "warning":"暂停前的汇总无法读取"}));
            row["paused"] = true.into();
            row["kind"] = a.kind.into();
            row["name"] = a.name.into();
            row["official"] = a.official.is_some().into();
            rows.insert(a.kind, row);
        }
    }
    Ok(rows)
}

pub(super) fn change(
    root: &Path,
    kind: &str,
    pause: Option<bool>,
    prior: Option<&Value>,
) -> Result<(), String> {
    let was_paused = paused(root, kind)?;
    if pause == Some(was_paused) {
        return Ok(());
    }
    let file = marker(root, kind);
    if pause == Some(false) {
        return fs::remove_file(file).map_err(|_| "无法恢复本地采集".into());
    }
    if pause.is_none() && !was_paused {
        return Err("请先暂停采集".into());
    }
    let empty = json!({"days":{}, "detected":false});
    let row = if pause.is_some() {
        prior.unwrap_or(&empty)
    } else {
        &empty
    };
    let serialized = serde_json::to_string(row).map_err(|_| "无法保存本地汇总")?;
    let tmp = crate::stage_atomic(&file, &serialized).map_err(|_| "无法写入采集设置")?;
    // Keep the previous paused summary visible until all index files are gone.
    if pause.is_none() && clear_files(&root.join(kind)).is_err() {
        let _ = fs::remove_file(tmp);
        return Err("部分索引未能清除，请检查目录权限后重试".into());
    }
    if fs::rename(&tmp, &file).is_err() {
        let _ = fs::remove_file(tmp);
        return Err("无法更新采集设置".into());
    }
    Ok(())
}

fn clear_files(path: &Path) -> std::io::Result<()> {
    // Never recursively delete a directory. Only the collector's hashed
    // indexes are ours, even if the user placed other files alongside them.
    if !path.try_exists()? {
        return Ok(());
    }
    if !fs::symlink_metadata(path)?.is_dir() {
        return Err(std::io::Error::other("非本地索引目录"));
    }
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("usage-v")
            && name.ends_with(".json")
            && entry.file_type()?.is_file()
            && name
                .strip_suffix(".json")
                .and_then(|v| v.rsplit('-').next())
                .is_some_and(|key| key.len() == 32 && key.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

#[test]
fn paused_source_survives_restart_and_clear_is_scoped() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join("codex");
    fs::create_dir(&path).unwrap();
    let file = path.join(format!("usage-v1-codex-{}.json", "1".repeat(32)));
    fs::write(&file, "{}").unwrap();
    fs::write(path.join("other.json"), "{}").unwrap();
    let row = json!({"days":{"2026-12-21":{}}});
    assert!(change(root, "../codex", Some(true), None).is_err());
    assert!(change(root, "codex", None, None).is_err());
    change(root, "codex", Some(true), Some(&row)).unwrap();
    assert_eq!(load(root).unwrap()["codex"]["days"], row["days"]);
    assert!(file.exists());
    change(root, "codex", None, None).unwrap();
    assert!(!file.exists());
    assert!(path.join("other.json").exists());
    assert_eq!(load(root).unwrap()["codex"]["days"], json!({}));
    change(root, "codex", Some(false), None).unwrap();
    assert!(!paused(root, "codex").unwrap());
}

#[test]
fn failed_clear_keeps_paused_snapshot_for_retry() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let row = json!({"days":{"2026-12-21":{}}});
    change(root, "pi", Some(true), Some(&row)).unwrap();
    fs::write(root.join("pi"), "unexpected file").unwrap();
    assert!(change(root, "pi", None, None).is_err());
    assert_eq!(load(root).unwrap()["pi"]["days"], row["days"]);
    assert_eq!(
        fs::read_to_string(root.join("pi")).unwrap(),
        "unexpected file"
    );
}
