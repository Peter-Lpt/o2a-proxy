//! Crash-consistent storage shared by the desktop and engine.
//!
//! Locks live on stable sidecars, never on the files replaced by rename. All five
//! previous files (including absent files) are journaled before the first rename.
//! Removing the journal is the commit point. An interrupted rollback is repeatable.
//! Journal paths are computed locally, never taken from untrusted JSON.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::create_private;

#[cfg(unix)]
pub fn create_private(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    File::options()
        .write(true)
        .read(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

fn adjacent(path: &Path, suffix: &str, hidden: bool) -> PathBuf {
    let mut name = std::ffi::OsString::from(if hidden { "." } else { "" });
    name.push(path.file_name().unwrap_or_default());
    name.push(suffix);
    path.with_file_name(name)
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn sync_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(parent(path))?.sync_all()?;
    #[cfg(windows)]
    let _ = path; // write-through rename in windows::replace
    Ok(())
}

fn regular(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => Ok(true),
        Ok(_) => Err(io::ErrorKind::InvalidInput.into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn contents(path: &Path) -> io::Result<Option<Vec<u8>>> {
    regular(path)?.then(|| fs::read(path)).transpose()
}

fn remove(path: &Path) -> io::Result<()> {
    if regular(path)? {
        fs::remove_file(path)?;
        sync_dir(path)?;
    }
    Ok(())
}

fn temp(path: &Path) -> PathBuf {
    adjacent(path, ".o2a.tmp", true)
}

/// Caller holds the config lock. Stale temporary files are never reused.
pub(crate) fn atomic_write(path: &Path, data: &[u8]) -> io::Result<()> {
    regular(path)?;
    let tmp = temp(path);
    remove(&tmp)?;
    let mut file = create_private(&tmp)?;
    let result = (|| {
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        #[cfg(unix)]
        fs::rename(&tmp, path)?;
        #[cfg(windows)]
        windows::replace(&tmp, path)?;
        sync_dir(path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

fn storage_error(error: io::Error) -> String {
    format!(
        "[CONFIG_IO] 配置目录读写失败，请检查文件类型、权限和剩余空间（{}）",
        error.kind()
    )
}

const RECOVERY: &str = "[RECOVERY_FAILED] 无法恢复上次保存，请检查原配置和凭据路径、权限及剩余空间，保留事务文件后重试";
const BACKUP: &str =
    "[BACKUP_INVALID] 未找到校验通过的成对备份，请手动核对 config.json.bak 和 auth.json.bak 后恢复";
const FILES: [&str; 2] = ["config.json", "auth.json"];

fn invalid(index: usize) -> String {
    let name = FILES[index];
    format!("[CONFIG_INVALID] {name} 缺失或内容无效，已拒绝保存，请检查该文件或从 {name}.bak 恢复")
}

fn parse(index: usize, bytes: Option<&[u8]>) -> Result<Option<Value>, String> {
    let Some(bytes) = bytes else { return Ok(None) };
    let value: Value = serde_json::from_slice(bytes).map_err(|_| invalid(index))?;
    if !value.is_object()
        || (index == 0
            && ["accounts", "services"].iter().any(|k| {
                value.get(k).is_some_and(|v| {
                    !v.as_array()
                        .is_some_and(|rows| rows.iter().all(Value::is_object))
                })
            }))
    {
        return Err(invalid(index));
    }
    Ok(Some(value))
}

fn lock(path: &Path) -> Result<File, String> {
    let file = match create_private(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            regular(path).map_err(storage_error)?;
            File::options()
                .read(true)
                .write(true)
                .open(path)
                .map_err(storage_error)?
        }
        Err(e) => return Err(storage_error(e)),
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err("[CONFIG_BUSY] 其他实例正在保存配置，请稍后重试".into())
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(storage_error(e)),
        }
    }
}

type Bytes = Option<Vec<u8>>;
// config, auth, config.bak, auth.bak, manifest
type Snapshot = [Bytes; 5];

#[derive(Serialize, Deserialize)]
struct Manifest {
    required: [bool; 2],
    backup: [Option<[u8; 32]>; 2],
}

fn hashes(config: &Bytes, auth: &Bytes) -> [Option<[u8; 32]>; 2] {
    [config, auth].map(|v| v.as_ref().map(|s| Sha256::digest(s).into()))
}

pub struct ConfigStore {
    _locks: [File; 2],
    paths: [PathBuf; 5],
    journal: PathBuf,
}

impl ConfigStore {
    /// Legacy engine configurations may be mounted read-only. A writer always
    /// creates persistent locks before touching either file. Checking *after*
    /// reading also catches a concurrent first save. Modern pairs are locked.
    pub fn read_current(
        config: &Path,
        auth: &Path,
    ) -> Result<(Option<Value>, Option<Value>), String> {
        let managed = || {
            [
                adjacent(config, ".lock", true),
                adjacent(auth, ".lock", true),
                adjacent(config, ".txn", true),
                adjacent(config, ".pair", true),
            ]
            .iter()
            .any(|p| p.try_exists().unwrap_or(true))
        };
        if !managed() {
            let cfg = contents(config).map_err(storage_error)?;
            let keys = contents(auth).map_err(storage_error)?;
            if !managed() {
                return Ok((parse(0, cfg.as_deref())?, parse(1, keys.as_deref())?));
            }
        }
        Self::open(config, auth)?.read()
    }

    /// Keep this guard for the complete read-modify-save operation. Do not nest opens.
    pub fn open(config: &Path, auth: &Path) -> Result<Self, String> {
        let normalize = |p: &Path| -> io::Result<PathBuf> {
            Ok(parent(p)
                .canonicalize()?
                .join(p.file_name().ok_or(io::ErrorKind::InvalidInput)?))
        };
        let config = normalize(config).map_err(storage_error)?;
        let auth = normalize(auth).map_err(storage_error)?;
        let paths = [
            config.clone(),
            auth.clone(),
            adjacent(&config, ".bak", false),
            adjacent(&auth, ".bak", false),
            adjacent(&config, ".pair", true),
        ];
        let journal = adjacent(&config, ".txn", true);
        let mut locks = [
            adjacent(&config, ".lock", true),
            adjacent(&auth, ".lock", true),
        ];
        locks.sort();
        let mut seen = std::collections::HashSet::new();
        for path in paths.iter().chain([&journal]).chain(&locks) {
            if !seen.insert(path.clone()) || !seen.insert(temp(path)) {
                return Err("[CONFIG_INVALID] 配置路径与凭据路径冲突".into());
            }
        }
        let store = Self {
            _locks: [lock(&locks[0])?, lock(&locks[1])?],
            paths,
            journal,
        };
        #[cfg(unix)]
        for path in store.paths.iter().chain([&store.journal]) {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            if let Ok(m) = fs::symlink_metadata(path) {
                if m.is_file() && m.nlink() == 1 && m.mode() & 0o077 != 0 {
                    // Never grant write access to a read-only legacy file.
                    fs::set_permissions(path, fs::Permissions::from_mode(m.mode() & 0o600))
                        .map_err(storage_error)?;
                }
            }
        }
        store.recover()?;
        for path in store.paths.iter().chain([&store.journal]) {
            remove(&temp(path)).map_err(storage_error)?;
        }
        Ok(store)
    }

    fn manifest(&self) -> Result<Option<Manifest>, String> {
        contents(&self.paths[4])
            .map_err(storage_error)?
            .map(|v| serde_json::from_slice(&v).map_err(|_| BACKUP.to_owned()))
            .transpose()
    }

    pub fn read(&self) -> Result<(Option<Value>, Option<Value>), String> {
        self.recover()?;
        let manifest = self.manifest()?;
        let load = |index: usize| {
            let data = contents(&self.paths[index]).map_err(storage_error)?;
            if data.is_none() && manifest.as_ref().is_some_and(|m| m.required[index]) {
                return Err(invalid(index));
            }
            parse(index, data.as_deref())
        };
        Ok((load(0)?, load(1)?))
    }

    pub fn save(&self, config: &Value, auth: &Value) -> Result<(), String> {
        self.save_pair(config, Some(auth))
    }

    pub(crate) fn save_pair(&self, config: &Value, auth: Option<&Value>) -> Result<(), String> {
        self.read()?;
        let before = self.snapshot()?;
        let cfg = serde_json::to_vec_pretty(config).map_err(|_| invalid(0))?;
        let credentials = auth
            .map(serde_json::to_vec_pretty)
            .transpose()
            .map_err(|_| invalid(1))?;
        parse(0, Some(&cfg))?;
        parse(1, credentials.as_deref())?;
        let manifest = Manifest {
            required: [true, credentials.is_some()],
            backup: hashes(&before[0], &before[1]),
        };
        let after = [
            Some(cfg),
            credentials,
            before[0].clone(),
            before[1].clone(),
            Some(serde_json::to_vec(&manifest).map_err(|_| BACKUP)?),
        ];
        self.commit(&before, &after, |_| Ok(()))
    }

    /// Only a verified matching backup can be restored automatically. Preserve
    /// even non-UTF8 damaged files separately, without rotating the good backup.
    pub fn restore_backup(&self) -> Result<(), String> {
        self.recover()?;
        let mut manifest = self.manifest()?.ok_or(BACKUP)?;
        let before = self.snapshot()?;
        if before[2].is_none() || hashes(&before[2], &before[3]) != manifest.backup {
            return Err(BACKUP.into());
        }
        for i in 0..2 {
            parse(i, before[i + 2].as_deref()).map_err(|_| BACKUP)?;
        }
        let suffix = format!(".damaged-{:016x}", rand::random::<u64>());
        for (path, data) in self.paths.iter().zip(&before).take(2) {
            if let Some(bytes) = data {
                let copy = adjacent(path, &suffix, false);
                let mut f = create_private(&copy).map_err(storage_error)?;
                f.write_all(bytes).map_err(storage_error)?;
                f.sync_all().map_err(storage_error)?;
                sync_dir(&copy).map_err(storage_error)?;
            }
        }
        manifest.required = [true, before[3].is_some()];
        let mut after = before.clone();
        after[0] = before[2].clone();
        after[1] = before[3].clone();
        after[4] = Some(serde_json::to_vec(&manifest).map_err(|_| BACKUP)?);
        self.commit(&before, &after, |_| Ok(()))
    }

    fn snapshot(&self) -> Result<Snapshot, String> {
        let mut snapshot = Snapshot::default();
        for (item, path) in snapshot.iter_mut().zip(&self.paths) {
            *item = contents(path).map_err(storage_error)?;
        }
        Ok(snapshot)
    }

    fn checksum(&self, payload: &[u8]) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(b"o2a-undo-v1");
        for p in &self.paths[..2] {
            hash.update(p.as_os_str().as_encoded_bytes());
            hash.update([0]);
        }
        hash.update(payload);
        hash.finalize().into()
    }

    fn recover(&self) -> Result<(), String> {
        let Some(data) = contents(&self.journal).map_err(|_| RECOVERY)? else {
            return Ok(());
        };
        let (digest, payload) = data.split_at_checked(32).ok_or(RECOVERY)?;
        if digest != self.checksum(payload) {
            return Err(RECOVERY.into());
        }
        let original: Snapshot = serde_json::from_slice(payload).map_err(|_| RECOVERY)?;
        for (path, old) in self.paths.iter().zip(&original) {
            if contents(path).map_err(|_| RECOVERY)? != *old {
                apply(path, old).map_err(|_| RECOVERY)?;
            }
        }
        remove(&self.journal).map_err(|_| RECOVERY.to_owned())
    }

    fn commit(
        &self,
        before: &Snapshot,
        after: &Snapshot,
        checkpoint: impl Fn(usize) -> io::Result<()>,
    ) -> Result<(), String> {
        let payload = serde_json::to_vec(before).map_err(|_| RECOVERY)?;
        let mut journal = self.checksum(&payload).to_vec();
        journal.extend(payload);
        atomic_write(&self.journal, &journal).map_err(storage_error)?;
        let write = || -> io::Result<()> {
            for (i, path) in self.paths.iter().enumerate() {
                // Always replace live files and backups to upgrade legacy permissions.
                apply(path, &after[i])?;
                checkpoint(i)?;
            }
            remove(&self.journal)
        };
        if let Err(e) = write() {
            if !self.journal.try_exists().map_err(storage_error)? {
                return Err("[CONFIG_IO] 新版已写入，但无法确认目录同步，请重新读取配置".into());
            }
            self.recover()?;
            return Err(storage_error(e));
        }
        Ok(())
    }
}

fn apply(path: &Path, bytes: &Bytes) -> io::Result<()> {
    match bytes {
        Some(data) => atomic_write(path, data),
        None => remove(path),
    }
}

#[test]
fn reject_broken_rows_but_preserve_legacy_string_references() {
    for data in [r#"{"accounts":[null]}"#, r#"{"services":[false]}"#] {
        assert!(parse(0, Some(data.as_bytes()))
            .unwrap_err()
            .contains("[CONFIG_INVALID]"));
    }
    assert!(parse(
        0,
        Some(br#"{"entry":{"accounts":["old"]},"services":[{"accounts":["old"]}]}"#)
    )
    .is_ok());
    assert!(parse(1, Some(br#"{"old":"fixture"}"#)).is_ok());
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn store(root: &Path) -> ConfigStore {
        ConfigStore::open(&root.join("config.json"), &root.join("auth.json")).unwrap()
    }

    fn proposed() -> Snapshot {
        ["{\"revision\":2}", "{\"key\":\"after\"}", "{}", "{}", "{}"]
            .map(|s| Some(s.as_bytes().to_vec()))
    }

    #[test]
    fn failed_commit_restores_all_five_files() {
        let dir = tempfile::tempdir().unwrap();
        let s = store(dir.path());
        for revision in 0..3 {
            let before = s.snapshot().unwrap();
            for fail_at in 0..5 {
                let result = s.commit(&before, &proposed(), |i| {
                    if i == fail_at {
                        Err(io::ErrorKind::PermissionDenied.into())
                    } else {
                        Ok(())
                    }
                });
                assert!(result.is_err());
                assert_eq!(s.snapshot().unwrap(), before);
                assert!(!s.journal.exists());
            }
            s.save(
                &json!({"revision":revision}),
                &json!({"a":{"key":"fixture"}}),
            )
            .unwrap();
        }
    }

    #[test]
    fn process_exit_replays_undo_before_engine_read() {
        const STEP: &str = "O2A_TEST_INTERRUPT_STEP";
        if let Ok(step) = std::env::var(STEP) {
            assert_eq!(fs::read("test.guard").unwrap(), STEP.as_bytes());
            let s = store(Path::new("."));
            let before = s.snapshot().unwrap();
            s.commit(&before, &proposed(), |i| {
                if i == step.parse::<usize>().unwrap() {
                    std::process::exit(42);
                }
                Ok(())
            })
            .unwrap();
            panic!("interruption checkpoint not reached");
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("test.guard"), STEP).unwrap();
        for revision in 0..3 {
            let before = store(root).snapshot().unwrap();
            let expected = store(root).read().unwrap();
            for step in 0..5 {
                let status = std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "storage::tests::process_exit_replays_undo_before_engine_read",
                    ])
                    .current_dir(root)
                    .env(STEP, step.to_string())
                    .status()
                    .unwrap();
                assert_eq!(status.code(), Some(42));
                let got =
                    ConfigStore::read_current(&root.join("config.json"), &root.join("auth.json"))
                        .unwrap();
                assert_eq!(got, expected);
                assert_eq!(store(root).snapshot().unwrap(), before);
            }
            store(root)
                .save(&json!({"revision": revision}), &json!({"a":"fixture"}))
                .unwrap();
        }
    }

    #[test]
    fn lost_credentials_and_invalid_utf8_are_recoverable_without_overwriting_damaged_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let s = store(dir.path());
        s.save(&json!({"revision":1}), &json!({"a":"first"}))
            .unwrap();
        let first = s.read().unwrap();
        s.save(&json!({"revision":2}), &json!({"a":"second"}))
            .unwrap();
        fs::remove_file(&s.paths[1]).unwrap();
        assert!(s.read().unwrap_err().contains("auth.json"));
        assert!(s.save(&json!({}), &json!({})).is_err());
        fs::write(&s.paths[0], [0xff, 0xfe]).unwrap();
        s.restore_backup().unwrap();
        assert_eq!(s.read().unwrap(), first);
        assert!(fs::read_dir(dir.path()).unwrap().flatten().any(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("config.json.damaged-")
                && fs::read(entry.path()).unwrap() == [0xff, 0xfe]
        }));
    }
}
