use super::*;
#[test]
#[ignore = "reads only local usage metadata from installed clients"]
fn installed_sources() {
    let temp = tempfile::tempdir().unwrap();
    for kind in ["dsh", "pi", "codex", "claude", "hermes"] {
        let Some(path) = default_path(kind).filter(|p| p.exists()) else {
            continue;
        };
        let cache = temp.path().join(kind);
        for _ in 0..2 {
            let started = Instant::now();
            let s = scan(kind, &path, &cache).unwrap();
            let ids: HashSet<_> = s.events.iter().map(|e| &e.id).collect();
            assert_eq!(ids.len(), s.events.len());
            println!(
                "{kind}: {:?} bytes={} events={} tokens={} warning={}",
                started.elapsed(),
                s.bytes,
                s.events.len(),
                s.events
                    .iter()
                    .map(|e| e.input + e.read + e.write + e.output)
                    .sum::<i64>(),
                s.warning
            );
        }
    }
}
use std::io::Write;

const PI: &str = r#"{"type":"message","id":"7","timestamp":"2026-11-03T00:00:00Z","message":{"role":"assistant","responseId":"chatcmpl-71","model":"model/a","content":"private-fixture","usage":{"input":4,"output":6,"cacheRead":3,"cacheWrite":2,"reasoning":2,"totalTokens":15,"cost":{"total":0.004}}}}"#;
#[test]
fn pi_append_rotation_and_repair() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let file = dir.join("pi.jsonl");
    let cache = dir.join("cache");
    let scan_pi = || scan("pi", dir, &cache).unwrap();
    let second = PI.replace("\"7\"", "\"8\"");
    fs::write(
        &file,
        format!("{}\n{PI}\n{}", " ".repeat(9000), &second[..60]),
    )
    .unwrap();
    let initial = scan_pi();
    assert_eq!(initial.events.len(), 1);
    let e = &initial.events[0];
    assert_eq!((e.input, e.output, e.read, e.write), (4, 6, 3, 2));
    assert_eq!(scan_pi().bytes, 0);
    let cp = fs::read_dir(&cache)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let cached = fs::read_to_string(&cp).unwrap();
    for field in [
        "private-fixture",
        "chatcmpl-71",
        "cost",
        "request_id",
        "quota",
    ] {
        assert!(!cached.contains(field));
    }
    // Existing indexes can contain fields from the retired report.
    let mut previous: serde_json::Value = serde_json::from_str(&cached).unwrap();
    previous["events"][0]["request_id"] = serde_json::json!("old-id");
    previous["state"]["quota"] = serde_json::json!([]);
    fs::write(&cp, previous.to_string()).unwrap();
    assert_eq!(scan_pi().bytes, 0);
    let mut f = fs::OpenOptions::new().append(true).open(&file).unwrap();
    writeln!(f, "{}", &second[60..]).unwrap();
    drop(f);
    let grown = scan_pi();
    assert!(grown.bytes < 3000);
    assert!(!fs::read_to_string(&cp).unwrap().contains("old-id"));
    assert_eq!(grown.events.len(), 2);
    fs::write(&cp, "corrupt").unwrap();
    assert_eq!(scan_pi().events, grown.events);
    fs::rename(&file, dir.join("pi.jsonl.1")).unwrap();
    fs::write(&file, PI).unwrap();
    assert_eq!(scan_pi().events, grown.events);
    fs::remove_file(dir.join("pi.jsonl.1")).unwrap();
    fs::write(&file, "broken\n").unwrap();
    let broken = scan_pi();
    assert!(broken.events.is_empty());
    assert!(broken.warning.contains("跳过"));
    fs::write(&file, format!("{second}\n")).unwrap();
    assert_eq!(
        scan_pi().events[0].id,
        grown.events.iter().find(|row| row.id != e.id).unwrap().id
    );
}
#[test]
fn dsh_version_fork_stream_and_appended_frames() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let cache = dir.join("cache");
    let file = dir.join("session.v3.jsonl.zstd");
    let old = dir.join("session.v2.jsonl");
    let row = r#"{"type":"assistant/message","time":1797130123456,"data":{"turn":2,"step":1,"message":{"id":"abc","source":{"model":"deepseek-a","replayState":{"response":{"responseId":"chatcmpl-x"}}}},"usage":{"inputTokens":7,"outputTokens":4,"cacheReadTokens":100,"totalTokens":111},"stream":[{"chunk":{"type":"usage","usage":{"inputTokens":1,"outputTokens":55}}}]}}"#;
    let attempt = r#"{"type":"assistant/attempt","time":1797130123455,"data":{"turn":2,"step":1,"stream":[{"chunk":{"type":"usage","usage":{"inputTokens":3,"outputTokens":1}}}]}}"#;
    let frame = |line: &str| zstd::encode_all(format!("{line}\n").as_bytes(), 1).unwrap();
    fs::write(old, row.replace("abc", "old")).unwrap();
    fs::write(&file, frame(&format!("{attempt}\n{row}"))).unwrap();
    let child = dir.join("fork");
    fs::create_dir(&child).unwrap();
    fs::write(child.join("session.jsonl"), format!("{row}\n")).unwrap();
    let query = || scan("dsh", dir, &cache).unwrap();
    let s = query();
    assert_eq!(s.events.len(), 1);
    let e = &s.events[0];
    assert_eq!((e.input, e.read, e.output), (7, 100, 4));
    assert_eq!(query().bytes, 0);
    let append = frame(&attempt.replace("step\":1", "step\":2"));
    fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap()
        .write_all(&append)
        .unwrap();
    let s = query();
    assert_eq!(s.events.len(), 2);
    assert_eq!(s.events.iter().map(|e| e.output).sum::<i64>(), 5);
    fs::write(&file, "broken").unwrap();
    let fallback = query();
    assert_eq!(fallback.events, s.events);
    assert!(fallback.warning.contains("失败"));
}
#[test]
fn codex_pair_snapshot_and_fork() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("rollout.jsonl");
    let meta =
        r#"{"type":"session_meta","timestamp":"2026-12-01T00:00:00Z","payload":{"id":"thread"}}"#;
    let record = r#"{"type":"token_usage_record","timestamp":"2026-12-01T00:01:00Z","payload":{"thread_id":"thread","model":"m","response_id":"resp_x","usage":{"input_tokens":200,"cached_input_tokens":190,"output_tokens":12,"reasoning_output_tokens":8}}}"#;
    let count = r#"{"type":"event_msg","timestamp":"2026-12-01T00:01:01Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":200,"cached_input_tokens":190,"output_tokens":12},"last_token_usage":{"input_tokens":200,"cached_input_tokens":190,"output_tokens":12}},"rate_limits":{"limit_id":"codex","primary":{"used_percent":45.0,"window_minutes":300,"resets_at":1797130123}}}}"#;
    fs::write(&file, format!("{meta}\n{record}\n")).unwrap();
    let query = || scan("codex", &file, &temp.path().join("cache")).unwrap();
    assert_eq!(query().events.len(), 1);
    let foreign = record
        .replace("\"thread\"", "\"foreign\"")
        .replace("resp_x", "resp_y");
    writeln!(
        fs::OpenOptions::new().append(true).open(&file).unwrap(),
        "{count}\n{count}\n{foreign}\n{count}"
    )
    .unwrap();
    let s = query();
    assert_eq!(s.events.len(), 1);
    assert_eq!(
        (s.events[0].input, s.events[0].output, s.events[0].read),
        (10, 12, 190)
    );
}
#[test]
fn claude_replayed_chunks_take_largest_output() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("session.jsonl");
    let row = r#"{"type":"assistant","timestamp":"2026-09-01T08:00:20Z","message":{"id":"msg_a","role":"assistant","usage":{"input_tokens":8,"cache_creation_input_tokens":26,"cache_read_input_tokens":99,"output_tokens":12}}}"#;
    fs::write(&file, format!("{row}\n{}\n", row.replace(":12", ":2"))).unwrap();
    let s = scan("claude", &file, &temp.path().join("cache")).unwrap();
    assert_eq!(s.events.len(), 1);
    let e = &s.events[0];
    assert_eq!((e.input, e.output, e.read, e.write), (8, 12, 99, 26));
}
#[test]
fn hermes_snapshot_does_not_stack_session_totals() {
    use rusqlite::Connection;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    let db = Connection::open(&path).unwrap();
    db.execute_batch("PRAGMA journal_mode=WAL;
        CREATE TABLE sessions(id,model,ended_at,started_at,input_tokens,output_tokens,cache_read_tokens,cache_write_tokens,api_call_count,estimated_cost_usd);
        INSERT INTO sessions VALUES ('old','old',NULL,1760000000,40,30,0,0,1,NULL),('s','a',NULL,1760000000,100,70,3,4,3,0.8);
        CREATE TABLE session_model_usage(session_id,model,task,last_seen,input_tokens,output_tokens,cache_read_tokens,cache_write_tokens,api_call_count,estimated_cost_usd);
        INSERT INTO session_model_usage VALUES ('s','a','',1760000010,70,40,2,3,2,0.4),('s','b','',1760000020,30,30,1,1,1,0.4);").unwrap();
    let query = || scan("hermes", &path, &dir.path().join("cache")).unwrap();
    let s = query();
    assert_eq!(s.events.len(), 3);
    assert!(s.events.iter().all(|e| !e.session.is_empty()));
    assert_eq!(s.events.iter().map(|e| e.input).sum::<i64>(), 140);
    assert_eq!(query().bytes, 0);
    db.execute(
        "UPDATE session_model_usage SET input_tokens=input_tokens+5 WHERE model='a'",
        [],
    )
    .unwrap();
    assert_eq!(query().events.iter().map(|e| e.input).sum::<i64>(), 145);
    drop(db);
    assert!(!sidecar(&path, "-wal").exists());
    assert_eq!(query().events.iter().map(|e| e.input).sum::<i64>(), 145);
    assert!(!sidecar(&path, "-wal").exists());
    assert!(!sidecar(&path, "-shm").exists());
}
#[test]
fn oversized_line_does_not_hide_next_event_and_unknown_codec_fails() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("a.jsonl");
    let cache = tmp.path().join("index");
    let mut file = File::create(&path).unwrap();
    std::io::copy(&mut std::io::repeat(b'X').take(MAX_LINE + 10), &mut file).unwrap();
    writeln!(file, "\n{PI}").unwrap();
    drop(file);
    assert!(scan("unknown", &path, &cache).is_err());
    assert!(!cache.exists());
    let s = scan("pi", &path, &cache).unwrap();
    assert_eq!(s.events.len(), 1);
    assert!(s.warning.contains("跳过 1"));
    assert_eq!(scan("pi", &path, &cache).unwrap().bytes, 0);
}

#[test]
fn additional_client_formats() {
    let root = tempfile::tempdir().unwrap();
    for (kind, path, raw) in [
        (
            "workbuddy",
            "projects/x.jsonl",
            r#"{"id":"a","timestamp":1760000000000,"message":{"usage":{"input_tokens":10,"output_tokens":2,"cache_read_input_tokens":4}}}"#,
        ),
        (
            "kimi",
            "sessions/wire.jsonl",
            r#"{"type":"usage.record","time":1760000000000,"usage":{"inputOther":6,"inputCacheRead":4,"output":2}}"#,
        ),
        (
            "openclaw",
            "sessions/x.jsonl",
            r#"{"type":"message","id":"a","timestamp":"2026-01-01T00:00:00Z","message":{"role":"assistant","usage":{"input":6,"cacheRead":4,"output":2}}}"#,
        ),
        (
            "qwen",
            "chats/x.jsonl",
            r#"{"type":"assistant","timestamp":1760000000000,"usageMetadata":{"promptTokenCount":10,"cachedContentTokenCount":4,"candidatesTokenCount":2}}"#,
        ),
        (
            "gemini",
            "chats/x.json",
            r#"{"sessionId":"a","messages":[{"type":"gemini","timestamp":"2026-01-01T00:00:00Z","tokens":{"input":10,"cached":4,"output":1,"thoughts":1}}]}"#,
        ),
    ] {
        let dir = root.path().join(kind);
        let p = dir.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, raw).unwrap();
        let v = scan(kind, &dir, &root.path().join(format!("index-{kind}"))).unwrap();
        assert_eq!(v.events.len(), 1, "{kind}");
        let e = &v.events[0];
        assert_eq!((e.input, e.output, e.read), (6, 2, 4), "{kind}");
    }
}

#[test]
fn read_only_client_databases() {
    let root = tempfile::tempdir().unwrap();
    for (kind,sql,total) in [
 ("opencode",r#"CREATE TABLE message(id,session_id,time_created,data);INSERT INTO message VALUES('m','s',1760000000000,'{"tokens":{"input":6,"output":2,"cache":{"read":4}}}');CREATE TABLE session_message AS SELECT * FROM message;"#,12),
 ("zcode","CREATE TABLE model_usage(id,session_id,started_at,model_id,input_tokens,output_tokens,cache_read_input_tokens,cache_creation_input_tokens); INSERT INTO model_usage VALUES('m','s',1760000000000,'z',6,2,4,0);",12),
 ("doubaowork","CREATE TABLE usage(id,session,ts_ms,model,input); INSERT INTO usage VALUES('m','s',1760000000000,'d',6);",6),
 ("antigravity","CREATE TABLE steps(idx,metadata,step_type,status);INSERT INTO steps VALUES(1,X'0A060880E2CFAA064A06100618022804',15,3);",12)
 ]{
 let path=root.path().join(format!("{kind}.db"));
 rusqlite::Connection::open(&path).unwrap().execute_batch(sql).unwrap();
 let v=scan(kind,&path,&root.path().join(kind)).unwrap();
 assert_eq!(v.events.len(),1,"{kind}");
 let e=&v.events[0];assert_eq!(e.input+e.output+e.read,total,"{kind}");
 }
}

#[test]
fn codex_equal_counters_across_sessions_and_replayed_files() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("sessions");
    let cache = root.path().join("index");
    fs::create_dir(&source).unwrap();
    for (file, id) in [("a", "1"), ("b", "2"), ("c", "1")] {
        let meta = serde_json::json!({"timestamp":"2026-01-01T00:00:00Z","type":"session_meta","payload":{"id":id}});
        let count = serde_json::json!({"timestamp":"2026-01-01T00:00:01Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":10,"cached_input_tokens":2,"output_tokens":4}}}});
        fs::write(
            source.join(format!("{file}.jsonl")),
            format!("{meta}\n{count}\n"),
        )
        .unwrap();
    }
    let cold = scan("codex", &source, &cache).unwrap();
    let warm = scan("codex", &source, &cache).unwrap();
    assert_eq!(cold.events.len(), 2);
    assert_eq!(cold.events, warm.events);
    assert_eq!(warm.bytes, 0);
    assert_eq!(warm.events[0].missing, [false, false, false, true]);
}
