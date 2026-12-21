//! Local, opt-in usage indexing. The only writable location is the instance cache.
//! No client configuration, credentials, prompts or response bodies are indexed.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};
mod database;
mod extra;
mod parse;
#[cfg(test)]
mod tests;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Event {
    pub id: String,
    pub timestamp: i64,
    pub model: String,
    pub input: i64,
    pub output: i64,
    pub read: i64,
    pub write: i64,
    pub request_id: String,
    pub session: String,
    pub cost: Option<f64>,
    pub calls: i64,
    pub aggregate: bool,
}

impl Event {
    fn valid(&self) -> bool {
        let parts = [self.input, self.output, self.read, self.write];
        (1..=253402300799).contains(&self.timestamp)
            && parts.iter().all(|n| (0..=1_000_000_000_000).contains(n))
            && parts.iter().any(|&n| n > 0)
            && (0..=1_000_000_000).contains(&self.calls)
    }
}

#[derive(Clone, Default)]
pub struct Scan {
    pub events: Vec<Event>,
    pub quota: Value,
    pub warning: String,
    /// Bytes read from JSONL / compressed sources (including append guards).
    /// Hermes reports SQLite pages loaded instead.
    pub bytes: u64,
}

pub fn default_path(kind: &str) -> Option<PathBuf> {
    super::adapter(kind)?.path()
}

fn digest(data: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(data))[..32].to_owned()
}

fn label(raw: &str) -> String {
    if raw.len() > 192
        || raw.starts_with("sk-")
        || !raw
            .chars()
            .all(|c| c.is_alphanumeric() || "-_.:@/+()[]# ".contains(c))
    {
        String::new()
    } else {
        raw.to_owned()
    }
}

const MAX_EVENTS: usize = 100_000;
const MAX_FILES: usize = 12_000;
const MIB: u64 = 1024 * 1024;
const MAX_CACHE: u64 = 96 * MIB;
const MAX_LINE: u64 = 8 * MIB;

#[derive(Default, Serialize, Deserialize)]
struct Index {
    stamp: Option<Stamp>,
    guard: String,
    offset: u64,
    state: parse::State,
    events: Vec<Event>,
    skipped: usize,
}
#[derive(Serialize, Deserialize, PartialEq)]
struct Stamp {
    len: u64,
    modified: SystemTime,
    wal: Option<(u64, SystemTime)>,
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut p = path.as_os_str().to_os_string();
    p.push(suffix);
    p.into()
}
fn stamp(path: &Path, db: bool) -> io::Result<Stamp> {
    let meta = path.metadata()?;
    let wal = if db {
        match sidecar(path, "-wal").metadata() {
            Ok(m) => Some((m.len(), m.modified()?)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        }
    } else {
        None
    };
    Ok(Stamp {
        len: meta.len(),
        modified: meta.modified()?,
        wal,
    })
}

fn generation(name: &str) -> Option<u32> {
    let stem = name
        .strip_suffix(".zstd")
        .or_else(|| name.strip_suffix(".zst"))
        .unwrap_or(name)
        .strip_suffix(".jsonl")?;
    if stem == "session" {
        return Some(0);
    }
    stem.strip_prefix("session.v")?.parse().ok()
}

fn files(kind: &str, path: &Path, deadline: Instant) -> Result<(Vec<PathBuf>, bool), String> {
    if path.is_file() {
        if database::supports(kind) || is_log(path) {
            return Ok((vec![path.to_owned()], false));
        }
        return Err("需要 JSONL 或 Zstandard 会话文件".into());
    }
    if !path.is_dir() {
        return Err("未找到本地来源，请检查路径".into());
    }
    if kind == "hermes" {
        return files(kind, &path.join("state.db"), deadline);
    }
    let mut out = Vec::new();
    let mut queue = vec![(path.to_owned(), 0)];
    let mut incomplete = false;
    let mut visited = 0;
    'dirs: while let Some((dir, depth)) = queue.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            if dir == path {
                return Err("无法读取会话目录".into());
            }
            incomplete = true;
            continue;
        };
        let mut latest = None;
        for child in entries {
            visited += 1;
            if visited > 100_000 || out.len() >= MAX_FILES || Instant::now() > deadline {
                incomplete = true;
                break 'dirs;
            }
            let Ok(child) = child else {
                incomplete = true;
                continue;
            };
            let Ok(ty) = child.file_type() else {
                incomplete = true;
                continue;
            };
            if ty.is_dir() {
                if depth < 12 {
                    queue.push((child.path(), depth + 1))
                } else {
                    incomplete = true
                }
            } else if ty.is_file() && extra::accepts(kind, &child.path()) {
                if kind == "dsh" {
                    if let Some(n) = generation(&child.file_name().to_string_lossy()) {
                        latest = latest.max(Some((n, child.path())));
                    }
                } else {
                    out.push(child.path())
                }
            }
        }
        if let Some((_, p)) = latest {
            out.push(p)
        }
    }
    out.sort();
    Ok((out, incomplete))
}

fn is_log(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    let name = name
        .strip_suffix(".zstd")
        .or_else(|| name.strip_suffix(".zst"))
        .unwrap_or(name);
    name.ends_with(".jsonl")
        || name
            .rsplit_once(".jsonl.")
            .is_some_and(|(_, n)| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
}

// Verify a grown file against two small byte ranges before resuming. A change of
// timestamp without growth or a shorter file always invalidates the cursor.
pub(super) fn guard(f: &mut File, len: u64, bytes: &mut u64) -> io::Result<String> {
    let mut buf = [0u8; 1024];
    let n = len.min(1024) as usize;
    f.rewind()?;
    if len > 1024 {
        f.read_exact(&mut buf[..512])?;
        f.seek(SeekFrom::Start(len - 512))?;
        f.read_exact(&mut buf[512..])?;
    } else {
        f.read_exact(&mut buf[..n])?
    }
    *bytes += n as u64;
    Ok(digest(&buf[..n]))
}

fn update_log(
    kind: &str,
    path: &Path,
    idx: &mut Index,
    s: &Stamp,
    bytes: &mut u64,
    deadline: Instant,
) -> io::Result<()> {
    let mut f = File::open(path)?;
    let compressed = matches!(
        path.extension().and_then(|s| s.to_str()),
        Some("zstd" | "zst")
    );
    let mut resume = false;
    if let Some(old) = &idx.stamp {
        resume =
            old.len < s.len && idx.offset <= old.len && guard(&mut f, old.len, bytes)? == idx.guard;
    }
    if !resume {
        *idx = Index::default()
    }
    idx.guard = guard(&mut f, s.len, bytes)?;
    if idx.state.session.is_empty() {
        idx.state.session = digest(path.parent().unwrap_or(path).as_os_str().as_encoded_bytes());
        if kind != "dsh" {
            // Rotated JSONL files can have no session header of their own.
            let path = path.to_string_lossy();
            let stem = path
                .rsplit_once(".jsonl")
                .map_or(path.as_ref(), |(prefix, _)| prefix);
            idx.state.session = digest(stem)
        }
    }
    let start = idx.offset;
    f.seek(SeekFrom::Start(start))?;
    let mut limited = f.take(s.len - start);
    let result = (|| {
        let reader: Box<dyn Read + '_> = if compressed {
            let mut decoder = zstd::Decoder::new(&mut limited)?;
            decoder.window_log_max(25)?;
            Box::new(decoder)
        } else {
            Box::new(&mut limited)
        };
        let mut reader = BufReader::with_capacity(64 * 1024, reader.take(1024 * MIB));
        let mut line = Vec::new();
        let mut decoded = 0;
        loop {
            if Instant::now() > deadline || idx.events.len() >= MAX_EVENTS || decoded >= 1024 * MIB
            {
                return Err(io::Error::other("limit"));
            }
            line.clear();
            let n = reader
                .by_ref()
                .take(MAX_LINE)
                .read_until(b'\n', &mut line)? as u64;
            if n == 0 {
                break;
            }
            decoded += n;
            if n == MAX_LINE && !line.ends_with(b"\n") {
                decoded += reader.skip_until(b'\n')? as u64;
                idx.skipped += 1;
                continue;
            }
            // Incomplete writes don't advance the durable JSONL cursor.
            if !line.ends_with(b"\n")
                && serde_json::from_slice::<serde::de::IgnoredAny>(&line).is_err()
            {
                if compressed {
                    return Err(io::Error::other("partial frame"));
                }
                decoded -= n;
                break;
            }
            if !idx.state.parse(kind, &line, &mut idx.events) {
                idx.skipped += 1
            }
        }
        idx.offset = if compressed { s.len } else { start + decoded };
        Ok(())
    })();
    *bytes += s.len - start - limited.limit();
    result
}

fn cached(path: &Path) -> Option<Index> {
    let f = File::open(path).ok()?;
    let n = f.metadata().ok()?.len();
    if n > MAX_CACHE {
        return None;
    }
    let mut buf = Vec::with_capacity(n as usize);
    f.take(n).read_to_end(&mut buf).ok()?;
    serde_json::from_slice(&buf).ok()
}

pub fn scan(kind: &str, path: &Path, cache_dir: &Path) -> Result<Scan, String> {
    if !matches!(
        kind,
        "dsh"
            | "pi"
            | "claude"
            | "codex"
            | "hermes"
            | "antigravity"
            | "workbuddy"
            | "opencode"
            | "zcode"
            | "doubaowork"
            | "kimi"
            | "gemini"
            | "openclaw"
            | "qwen"
    ) {
        return Err("不支持此本地来源".into());
    }
    let deadline = Instant::now() + Duration::from_secs(25);
    let (paths, incomplete) = files(kind, path, deadline)?;
    let mut warnings = Vec::new();
    if incomplete {
        warnings.push("目录读取不完整或超出上限".to_owned())
    }
    if paths.is_empty() {
        warnings.push("未发现支持的会话文件".into())
    }
    fs::create_dir_all(cache_dir).map_err(|_| "无法创建索引目录")?;
    let keys: Vec<_> = paths
        .iter()
        .map(|p| {
            format!(
                "usage-v1-{kind}-{}.json",
                digest(p.as_os_str().as_encoded_bytes())
            )
        })
        .collect();
    let active: HashSet<_> = keys.iter().cloned().collect();
    let mut cache_size = 0u64;
    for entry in fs::read_dir(cache_dir)
        .map_err(|_| "无法读取索引目录")?
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("usage-v1-")
            && name.ends_with(".json")
            && entry.file_type().is_ok_and(|t| t.is_file())
        {
            if !incomplete && !active.contains(&name) && fs::remove_file(entry.path()).is_ok() {
                continue;
            }
            cache_size += entry.metadata().map_or(0, |m| m.len());
        }
    }
    let mut out = Scan::default();
    let mut events = BTreeMap::new();
    let mut failed = 0;
    let mut skipped = 0;
    let mut limited = false;
    let mut quota = HashMap::new();
    let db = database::supports(kind);
    for (path, key) in paths.iter().zip(keys) {
        if Instant::now() > deadline || events.len() >= MAX_EVENTS {
            limited = true;
            break;
        }
        let cp = cache_dir.join(key);
        let mut idx = cached(&cp).unwrap_or_default();
        let Ok(s) = stamp(path, db) else {
            failed += 1;
            continue;
        };
        if idx.stamp.as_ref() != Some(&s) {
            if out.bytes >= 256 * MIB {
                limited = true;
            } else {
                let update = if db {
                    database::read(kind, path, &mut idx, &mut out.bytes)
                } else if kind == "gemini" && path.extension().is_some_and(|s| s == "json") {
                    extra::gemini(path, &mut idx, &mut out.bytes)
                } else {
                    update_log(kind, path, &mut idx, &s, &mut out.bytes, deadline)
                };
                if update.is_err() {
                    failed += 1;
                    idx = cached(&cp).unwrap_or_default();
                } else {
                    idx.stamp = Some(s);
                    let old = cp.metadata().map_or(0, |m| m.len());
                    let save = (|| -> io::Result<()> {
                        let buf = serde_json::to_vec(&idx)?;
                        let new = cache_size.saturating_sub(old) + buf.len() as u64;
                        if new > MAX_CACHE {
                            return Err(io::Error::other("cache limit"));
                        }
                        let mut file = tempfile::NamedTempFile::new_in(cache_dir)?;
                        std::io::Write::write_all(&mut file, &buf)?;
                        file.persist(&cp)?;
                        cache_size = new;
                        Ok(())
                    })();
                    if save.is_err() {
                        limited = true
                    }
                }
            }
        }
        skipped += idx.skipped;
        for q in idx.state.quota {
            let entry = quota.entry(q.label.clone()).or_insert_with(|| q.clone());
            if entry.updated_at < q.updated_at {
                *entry = q
            }
        }
        for ev in idx.events {
            if !ev.valid() {
                continue;
            }
            if events.len() >= MAX_EVENTS {
                limited = true;
                break;
            }
            let entry = events.entry(ev.id.clone()).or_insert_with(|| ev.clone());
            if (ev.output, ev.timestamp) > (entry.output, entry.timestamp) {
                *entry = ev
            }
        }
    }
    if limited {
        warnings.push("索引达到资源上限或写入失败，统计可能不完整".into())
    }
    if skipped > 0 {
        warnings.push(format!("跳过 {skipped} 条无效或过长记录"))
    }
    if failed > 0 {
        if failed == paths.len() && events.is_empty() {
            return Err("读取失败，请检查格式、权限、文件完整性或稍后重试".into());
        }
        warnings.push(format!("{failed} 个文件读取失败，保留可用索引"))
    }
    if kind == "hermes" {
        warnings.push("会话模型汇总按末次使用日期归属，无法逐请求匹配".into())
    }
    out.events = events.into_values().collect();
    out.events.sort_by_key(|e| e.timestamp);
    let mut quota: Vec<_> = quota.into_values().collect();
    quota.sort_by(|a, b| a.label.cmp(&b.label));
    if !quota.is_empty() {
        out.quota = serde_json::json!(quota)
    }
    out.warning = warnings.join("；");
    Ok(out)
}
