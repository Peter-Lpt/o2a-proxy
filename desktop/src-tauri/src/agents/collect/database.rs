//! Query only accounting fields. Never load Hermes messages or configuration.
//! session_model_usage includes auxiliary calls and model switches. sessions is
//! a fallback for older data, never an additional rollup over the same calls.
use super::{digest, label, sidecar, Event, Index, MAX_EVENTS};
use rusqlite::{Connection, OpenFlags};
use std::{
    io,
    path::Path,
    time::{Duration, Instant},
};

pub(super) fn supports(kind: &str) -> bool {
    matches!(
        kind,
        "hermes" | "zcode" | "opencode" | "antigravity" | "doubaowork"
    )
}
pub(super) fn read(kind: &str, path: &Path, index: &mut Index, bytes: &mut u64) -> io::Result<()> {
    if sidecar(path, "-wal").exists() && !sidecar(path, "-shm").exists() {
        return Err(io::Error::other("missing WAL index"));
    }
    query(kind, path, index, bytes)
        .map_err(|_| io::Error::other("unsupported or unavailable database"))
}

fn query(kind: &str, path: &Path, index: &mut Index, bytes: &mut u64) -> rusqlite::Result<()> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let mut db = if sidecar(path, "-wal").exists() {
        Connection::open_with_flags(path, flags)?
    } else {
        // SQLite may create new WAL/SHM files even for a read-only connection
        // to a closed WAL database. Use immutable only for a settled snapshot.
        if sidecar(path, "-journal").exists() {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let mut url =
            tauri::Url::from_file_path(path).map_err(|_| rusqlite::Error::InvalidQuery)?;
        url.set_query(Some("immutable=1&mode=ro"));
        Connection::open_with_flags(url.as_str(), flags | OpenFlags::SQLITE_OPEN_URI)?
    };
    db.busy_timeout(Duration::from_millis(250))?;
    let start = Instant::now();
    db.progress_handler(1000, Some(move || start.elapsed() > Duration::from_secs(3)))?;
    db.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; PRAGMA mmap_size=0; PRAGMA cache_size=-2048; BEGIN;")?;
    let page_bytes: i64 = db.query_row("PRAGMA page_size", [], |r| r.get(0))?;
    let events = if kind == "hermes" {
        hermes(&db)?
    } else {
        other(&db, kind, path)?
    };
    let mut misses = 0;
    let mut hi = 0;
    // SAFETY: the open connection lives for this synchronous statistics query.
    // Both counters are local, valid output pointers; the last arg disables reset.
    unsafe {
        rusqlite::ffi::sqlite3_db_status(
            db.handle(),
            rusqlite::ffi::SQLITE_DBSTATUS_CACHE_MISS,
            &mut misses,
            &mut hi,
            0,
        );
    }
    *bytes += page_bytes as u64 * (misses.max(0) as u64);
    index.events = events;
    Ok(())
}
fn hermes(db: &Connection) -> rusqlite::Result<Vec<Event>> {
    let detailed:bool=db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='session_model_usage' AND type='table')",
        [],|r|r.get(0)
    )?;
    let mut sql = String::from(
        "SELECT id,coalesce(model,''),coalesce(ended_at,started_at),
         input_tokens,output_tokens,cache_read_tokens,cache_write_tokens FROM sessions s",
    );
    if detailed {
        sql.push_str(
            " WHERE NOT EXISTS (SELECT 1 FROM session_model_usage m WHERE m.session_id=s.id)
             UNION ALL
             SELECT session_id,model,max(last_seen),sum(input_tokens),sum(output_tokens),
             sum(cache_read_tokens),sum(cache_write_tokens)
             FROM session_model_usage GROUP BY session_id,model",
        );
    }
    sql.push_str(" LIMIT ?1");
    let mut stmt = db.prepare(&sql)?;
    let rows = stmt.query_map([MAX_EVENTS as i64 + 1], |r| {
        let raw: String = r.get(0)?;
        let model: String = r.get(1)?;
        let parts = [r.get::<_, Option<i64>>(3)?, r.get(4)?, r.get(5)?, r.get(6)?];
        let [input, output, read, write] = parts.map(Option::unwrap_or_default);
        Ok(Event {
            missing: parts.map(|n| n.is_none()),
            id: digest(format!("hermes|{raw}|{model}")),
            model: label(&model),
            session: digest(raw),
            timestamp: r.get::<_, Option<f64>>(2)?.unwrap_or_default() as i64,
            input,
            output,
            read,
            write,
        })
    })?;
    let mut events = Vec::new();
    for (i, row) in rows.enumerate() {
        if i == MAX_EVENTS {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let ev = row?;
        if ev.valid() {
            events.push(ev)
        }
    }
    Ok(events)
}

// Only accounting fields cross the SQLite boundary. Migrated OpenCode messages
// keep their IDs, so prefer the new table and skip already seen IDs.
fn other(db: &Connection, kind: &str, path: &Path) -> rusqlite::Result<Vec<Event>> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut queries = Vec::new();
    match kind {
 "antigravity"=>{
 let session=path.file_stem().and_then(|s|s.to_str()).unwrap_or_default();
 let mut stmt=db.prepare("SELECT idx,metadata FROM steps WHERE step_type=15 AND status=3 AND length(metadata)<=1048576 LIMIT ?1")?;
 let mut rows=stmt.query([MAX_EVENTS as i64+1])?;
 while let Some(r)=rows.next()?{
 let blob:Vec<u8>=r.get(1)?;
 if let Some(mut e)=step(&blob,session){
 e.id=digest(format!("agy:{session}:{}",r.get::<_,i64>(0)?));
 if e.valid(){out.push(e)}
 }
 }
 if out.len()>MAX_EVENTS{return Err(rusqlite::Error::InvalidQuery)}
 return Ok(out)
 }
 "doubaowork"=>queries.push("SELECT id,session,ts_ms,model,input,NULL,NULL,NULL FROM usage".to_owned()),
 "zcode"=>queries.push("SELECT id,session_id,started_at,model_id,input_tokens,output_tokens,cache_read_input_tokens,cache_creation_input_tokens FROM model_usage".to_owned()),
 "opencode"=>for table in ["session_message","message"] {
 if db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",[table],|r|r.get::<_,bool>(0))? {
 queries.push(format!("SELECT id,session_id,time_created,coalesce(data->>'$.model.id',data->>'$.modelID',''),
 data->>'$.tokens.input',coalesce(data->>'$.tokens.output',0)+coalesce(data->>'$.tokens.reasoning',0),
 data->>'$.tokens.cache.read',data->>'$.tokens.cache.write' FROM {table} WHERE json_valid(data) AND json_type(data,'$.tokens')='object'"));
 }
 },
 _=>return Err(rusqlite::Error::InvalidQuery)
 }
    if queries.is_empty() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    for query in queries {
        let mut stmt = db.prepare(&(query + " LIMIT ?1"))?;
        let mut rows = stmt.query([MAX_EVENTS as i64 + 1])?;
        while let Some(r) = rows.next()? {
            let id = digest(format!("{kind}:{}", r.get::<_, String>(0)?));
            if !seen.insert(id.clone()) {
                continue;
            }
            if seen.len() > MAX_EVENTS {
                return Err(rusqlite::Error::InvalidQuery);
            }
            let n = |i: usize| r.get::<_, Option<i64>>(i).map(Option::unwrap_or_default);
            let parts = [r.get::<_, Option<i64>>(4)?, r.get(5)?, r.get(6)?, r.get(7)?];
            let [input, output, read, write] = parts.map(Option::unwrap_or_default);
            let e = Event {
                missing: parts.map(|n| n.is_none()),
                id,
                session: r
                    .get::<_, Option<String>>(1)?
                    .filter(|s| !s.is_empty())
                    .map(digest)
                    .unwrap_or_default(),
                timestamp: n(2)? / 1000,
                model: label(&r.get::<_, Option<String>>(3)?.unwrap_or_default()),
                input,
                output,
                read,
                write,
            };
            if e.valid() {
                out.push(e)
            }
        }
    }
    Ok(out)
}

// Antigravity step metadata uses protobuf wire fields. Skip unknown fields
// without decoding conversation content. Field numbers checked against VibeBar.
fn varint(data: &mut &[u8]) -> Option<u64> {
    let mut v = 0;
    for shift in (0..64).step_by(7) {
        let (&b, tail) = data.split_first()?;
        *data = tail;
        if shift == 63 && b > 1 {
            return None;
        }
        v |= u64::from(b & 127) << shift;
        if b < 128 {
            return Some(v);
        }
    }
    None
}
fn fields(mut data: &[u8]) -> Option<[Option<&[u8]>; 21]> {
    let mut result = [None; 21];
    while !data.is_empty() {
        let tag = varint(&mut data)?;
        let raw = match tag & 7 {
            0 => {
                let before = data;
                varint(&mut data)?;
                &before[..before.len() - data.len()]
            }
            wire @ (1 | 2 | 5) => {
                let n = match wire {
                    1 => 8,
                    5 => 4,
                    _ => usize::try_from(varint(&mut data)?).ok()?,
                };
                let (a, b) = data.split_at_checked(n)?;
                data = b;
                a
            }
            _ => return None,
        };
        if let Some(slot) = result.get_mut((tag >> 3) as usize) {
            *slot = Some(raw)
        }
    }
    Some(result)
}
fn step(blob: &[u8], session: &str) -> Option<Event> {
    let m = fields(blob)?;
    if let Some(reference) = m[20] {
        if let Some(source) = fields(reference)?[4] {
            if !source.is_empty() && !source.eq_ignore_ascii_case(session.as_bytes()) {
                return None;
            }
        }
    }
    let time = fields(m[1]?)?;
    let usage = fields(m[9]?)?;
    let number = |mut v: &[u8]| i64::try_from(varint(&mut v)?).ok();
    let n = |i: usize| usage[i].and_then(number).unwrap_or_default();
    let output = if usage[10].is_some() {
        n(10).checked_add(n(9))?
    } else {
        n(3)
    };
    Some(Event {
        session: digest(session),
        timestamp: number(time[1]?)?,
        missing: [
            usage[2].is_none(),
            usage[3].is_none() && usage[10].is_none(),
            usage[5].is_none(),
            usage[4].is_none(),
        ],
        input: n(2),
        output,
        read: n(5),
        write: n(4),
        ..Default::default()
    })
}
