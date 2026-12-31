//! Black-box checks through the API shared by the desktop and engine.
//! Every configuration, credential and stats file lives in a disposable directory.
use o2a_config::{load_config_at, storage::ConfigStore};
use serde_json::{json, Value};
use std::{fs, path::Path, process::Command, thread, time::Duration};
use tempfile::tempdir;

fn open(root: &Path) -> Result<ConfigStore, String> {
    ConfigStore::open(&root.join("config.json"), &root.join("auth.json"))
}

fn pair(rev: u64) -> (Value, Value) {
    (
        json!({
            "revision":rev,
            "accounts":[{"id":"acc-1","name":"fixture","openai_url":"http://127.0.0.1:1/v1"}],
            "services":[{"id":"svc-12345678","comment":"mock","account":"acc-1",
                         "client":"openai","listen_address":18080,"model":"mock"}]
        }),
        json!({"acc-1":{"type":"api_key","key":format!("sk-fixture-{rev}")}}),
    )
}

fn save(root: &Path, rev: u64) -> Result<(), String> {
    let (config, auth) = pair(rev);
    open(root)?.save(&config, &auth)
}

// Check disk contents directly, before a subsequent open could repair anything.
fn check_disk(root: &Path, rev: u64) {
    let (config, auth) = pair(rev);
    for (file, expected) in [("config.json", config), ("auth.json", auth)] {
        let raw = fs::read(root.join(file)).unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&raw).unwrap(), expected);
    }
}

#[test]
fn backup_failure_does_not_commit_half_a_pair() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    save(root, 1).unwrap();
    let obstacle = root.join("auth.json.bak");
    fs::create_dir(&obstacle).unwrap();
    let error = save(root, 2).unwrap_err();
    assert!(!error.contains("sk-fixture-"));
    check_disk(root, 1);
    fs::remove_dir(obstacle).unwrap();
    save(root, 3).unwrap();
    check_disk(root, 3);
    open(root).unwrap().restore_backup().unwrap();
    check_disk(root, 1);
}

#[test]
fn corrupt_journal_blocks_reads_and_writes_without_echoing_data() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    save(root, 1).unwrap();
    let journal = root.join(".config.json.txn");
    let damaged = br#"{"config":null,"auth":"sk-fixture-damaged""#;
    fs::write(&journal, damaged).unwrap();
    let err = open(root).err().expect("must not trust broken journal");
    assert!(!err.contains("sk-fixture-"));
    assert!(save(root, 2).is_err());
    assert_eq!(fs::read(journal).unwrap(), damaged);
    check_disk(root, 1);
}

#[test]
fn conflicting_backup_cannot_replace_current_credentials() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    save(root, 1).unwrap();
    save(root, 2).unwrap();
    fs::write(root.join("auth.json.bak"), pair(3).1.to_string()).unwrap();
    let error = open(root).unwrap().restore_backup().unwrap_err();
    assert!(!error.contains("sk-fixture-"));
    check_disk(root, 2);
}

#[cfg(unix)]
#[test]
fn credentials_backups_and_control_files_are_private_even_on_upgrade() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir().unwrap();
    let root = dir.path();
    let (config, auth) = pair(1);
    for (name, data) in [("config.json", config), ("auth.json", auth)] {
        let file = root.join(name);
        fs::write(&file, data.to_string()).unwrap();
        fs::set_permissions(file, fs::Permissions::from_mode(0o644)).unwrap();
    }
    save(root, 2).unwrap();
    assert!(root.join("auth.json.bak").is_file());
    for entry in fs::read_dir(root).unwrap() {
        let file = entry.unwrap();
        let mode = file.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{}", file.path().display());
    }
}

#[cfg(unix)]
#[test]
fn permission_failure_leaves_last_generation_readable() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir().unwrap();
    let root = dir.path();
    save(root, 1).unwrap();
    let original = fs::metadata(root).unwrap().permissions();
    fs::set_permissions(root, fs::Permissions::from_mode(0o500)).unwrap();
    if fs::write(root.join("probe"), []).is_ok() {
        // Privileged runners can bypass directory modes. Exercise a read-only
        // filesystem error by using a directory where a regular file is required.
        fs::create_dir(root.join("auth.json.bak")).unwrap();
    }
    let result = save(root, 2);
    fs::set_permissions(root, original).unwrap();
    assert!(result.is_err());
    check_disk(root, 1);
}

#[test]
fn migration_keeps_service_identity_and_stats_across_save_and_restore() {
    // A child ensures a caller's auth override can never redirect the loader.
    if std::env::var_os("O2A_AUTH").is_some() {
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "migration_keeps_service_identity_and_stats_across_save_and_restore",
            ])
            .env_remove("O2A_AUTH")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let dir = tempdir().unwrap();
    let root = dir.path();
    let file = root.join("config.json");
    let mut legacy = pair(1).0;
    legacy["services"][0].as_object_mut().unwrap().remove("id");
    legacy["accounts"][0]["api_key"] = json!("sk-fixture-original");
    fs::write(&file, legacy.to_string()).unwrap();
    let services = load_config_at(&file);
    assert_eq!(services.len(), 1);
    let id = &services[0].id;
    assert!(id.starts_with("svc-"));
    assert_eq!(services[0].api_key(), "sk-fixture-original");
    let stats = root.join("data/records/history.jsonl");
    fs::create_dir_all(stats.parent().unwrap()).unwrap();
    let record = json!({"service_id":id,"input_tokens":1_000_000_000}).to_string();
    fs::write(&stats, &record).unwrap();
    let registry = root.join("service_ids.json");
    let ids = fs::read(&registry).unwrap();
    {
        let store = open(root).unwrap();
        let (config, auth) = store.read().unwrap();
        assert!(auth.is_none());
        let mut migrated = config.unwrap();
        migrated["accounts"][0]
            .as_object_mut()
            .unwrap()
            .remove("api_key");
        store.save(&migrated, &pair(2).1).unwrap();
        store.save(&migrated, &pair(3).1).unwrap();
        store.restore_backup().unwrap();
    }
    let reloaded = load_config_at(&file);
    assert_eq!(reloaded.len(), 1);
    assert_eq!(&reloaded[0].id, id);
    assert_eq!(reloaded[0].account.id, "acc-1");
    assert_eq!(reloaded[0].api_key(), "sk-fixture-2");
    assert_eq!(fs::read(registry).unwrap(), ids);
    assert_eq!(fs::read_to_string(stats).unwrap(), record);
}

#[test]
fn process_lock_serializes_updates_and_survives_abnormal_exit() {
    const TEST: &str = "process_lock_serializes_updates_and_survives_abnormal_exit";
    const WORKERS: u64 = 4;
    const WRITES: u64 = 5;
    if let Some(mode) = std::env::var_os("O2A_TEST_WORKER") {
        let root = Path::new(".");
        assert_eq!(
            fs::read_to_string(root.join("test-directory")).unwrap(),
            TEST
        );
        if mode == "crash" {
            let _locked = open(root).unwrap();
            std::process::exit(73); // skip Drop, as with process termination
        }
        for _ in 0..WRITES {
            let store = open(root).unwrap();
            let (config, auth) = store.read().unwrap();
            let rev = config.unwrap()["revision"].as_u64().unwrap();
            assert_eq!(auth.unwrap(), pair(rev).1);
            thread::sleep(Duration::from_millis(5));
            let (config, auth) = pair(rev + 1);
            store.save(&config, &auth).unwrap();
        }
        return;
    }
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("test-directory"), TEST).unwrap();
    save(root, 0).unwrap();
    let spawn = |mode: &str| {
        Command::new(std::env::current_exe().unwrap())
            .current_dir(root)
            .args(["--exact", TEST])
            .env("O2A_TEST_WORKER", mode)
            .spawn()
            .unwrap()
    };
    assert_eq!(spawn("crash").wait().unwrap().code(), Some(73));
    let workers: Vec<_> = (0..WORKERS).map(|_| spawn("write")).collect();
    let statuses: Vec<_> = workers.into_iter().map(|mut c| c.wait().unwrap()).collect();
    assert!(statuses.iter().all(|s| s.success()));
    check_disk(root, WORKERS * WRITES);
}

#[test]
fn truncated_credentials_are_preserved_before_verified_restore() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    save(root, 1).unwrap();
    save(root, 2).unwrap();
    let broken = b"{\"acc-1\":\"sk-fixture-truncated\xff";
    fs::write(root.join("auth.json"), broken).unwrap();
    let err = save(root, 3).unwrap_err();
    assert!(err.starts_with("[CONFIG_INVALID]"));
    assert!(!err.contains("sk-fixture-"));
    assert_eq!(fs::read(root.join("auth.json")).unwrap(), broken);
    open(root).unwrap().restore_backup().unwrap();
    check_disk(root, 1);
    let copy = fs::read_dir(root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("auth.json.damaged-")
        })
        .unwrap();
    assert_eq!(fs::read(&copy).unwrap(), broken);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(copy).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[cfg(unix)]
#[test]
fn backup_symlink_cannot_modify_an_unrelated_file() {
    use std::os::unix::fs::symlink;
    let dir = tempdir().unwrap();
    let root = dir.path();
    save(root, 1).unwrap();
    let other = root.join("unrelated");
    fs::write(&other, b"keep").unwrap();
    symlink(&other, root.join("auth.json.bak")).unwrap();
    assert!(save(root, 2).is_err());
    check_disk(root, 1);
    assert_eq!(fs::read(other).unwrap(), b"keep");
}
