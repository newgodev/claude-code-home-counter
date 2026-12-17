use chrono::{DateTime, Local, TimeZone, Timelike, Utc};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Instant, UNIX_EPOCH};

const CACHE_VERSION: u32 = 2;

fn get_price(model: &str) -> Option<[f64; 4]> {
    match model {
        // Claude Code & Anthropic models (USD / 1M tokens: input, output, cache read, cache write)
        "claude-opus-5" | "claude-opus-4-8" | "claude-opus-4-7" | "claude-opus-4-6" => {
            Some([5.0, 25.0, 0.5, 6.25])
        }
        "claude-opus-5-5" | "claude-opus-5-5-high" => Some([4.0, 20.0, 0.2, 5.0]),
        "claude-opus-4-1" | "claude-opus-4" => Some([15.0, 75.0, 1.5, 18.75]),
        "claude-sonnet-5-5" | "claude-sonnet-5-5-high" | "claude-sonnet-5" => {
            Some([2.0, 10.0, 0.2, 2.5])
        }
        "claude-sonnet-4-6" | "claude-sonnet-4-5" | "claude-sonnet-4" | "claude-3-7-sonnet" => {
            Some([3.0, 15.0, 0.3, 3.75])
        }
        "claude-fable-5-1" => Some([10.0, 50.0, 0.25, 12.5]),
        "claude-fable-5" => Some([10.0, 50.0, 1.0, 12.5]),
        "claude-haiku-4-5" => Some([1.0, 5.0, 0.1, 1.25]),
        "claude-3-5-haiku" => Some([0.8, 4.0, 0.08, 1.0]),
        // Google Antigravity / Gemini models
        "gemini-4-neon-xhigh" | "gemini-4-neon-high" => Some([2.0, 12.0, 0.2, 2.5]),
        "gemini-4-carbon-high" => Some([5.0, 25.0, 0.5, 6.25]),
        "gemini-4-hydrogen-xhigh" => Some([1.25, 10.0, 0.125, 1.5]),
        "gemini-4-hydrogen-tiered-high" | "gemini-4-hydrogen-tiered-xhigh" => {
            Some([0.5, 3.0, 0.05, 0.6])
        }
        _ => {
            let m = model.to_ascii_lowercase();
            if m.contains("carbon") {
                Some([5.0, 25.0, 0.5, 6.25])
            } else if m.contains("neon") || m.contains("pro") {
                Some([2.0, 12.0, 0.2, 2.5])
            } else if m.contains("hydrogen") || m.contains("flash") {
                Some([0.5, 3.0, 0.05, 0.6])
            } else if m.contains("fable") {
                Some([10.0, 50.0, 0.25, 12.5])
            } else if m.contains("opus") {
                Some([4.0, 20.0, 0.2, 5.0])
            } else if m.contains("sonnet") {
                Some([2.0, 10.0, 0.2, 2.5])
            } else if m.contains("haiku") {
                Some([1.0, 5.0, 0.1, 1.25])
            } else {
                None
            }
        }
    }
}

fn parse_ts(s: &str) -> Option<DateTime<Local>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|dt| dt.with_timezone(&Local))
}

fn file_sig(p: &Path) -> Option<(u64, u64)> {
    let md = fs::metadata(p).ok()?;
    let mtime = md
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos() as u64;
    Some((mtime, md.len()))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct DayRec {
    s: u64,
    m: u64,
    t: u64,
    tok: u64,
    c: f64,
    sv: f64,
    cm: HashMap<String, f64>,
    bm: HashMap<String, u64>,
    u: HashMap<String, [u64; 4]>,
    h: [u64; 24],
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct HourRec {
    m: u64,
    bm: HashMap<String, u64>,
    cm: HashMap<String, f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FileCacheEntry {
    src: String,
    sub: bool,
    sig: (u64, u64),
    offset: u64,
    title: Option<String>,
    first: Option<i64>,
    last: Option<i64>,
    last_model: Option<String>,
    days: HashMap<String, DayRec>,
    hours: HashMap<String, HourRec>,
    slots: HashMap<i64, u64>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct DiskCache {
    version: u32,
    files: HashMap<String, FileCacheEntry>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct AgMetaItem {
    title: Option<String>,
    sub: Option<bool>,
    running: Option<bool>,
}

struct WorkItem {
    path: PathBuf,
    path_str: String,
    src: &'static str,
    sub: bool,
    title: Option<String>,
    running: bool,
    sig: (u64, u64),
}

fn scan_claude(path: &Path, sub: bool, sig: (u64, u64)) -> FileCacheEntry {
    let mut days: HashMap<String, DayRec> = HashMap::new();
    let mut hours: HashMap<String, HourRec> = HashMap::new();
    let mut slots: HashMap<i64, u64> = HashMap::new();
    let mut title: Option<String> = None;
    let mut first: Option<i64> = None;
    let mut last: Option<i64> = None;
    let mut last_model: Option<String> = None;
    let mut seen_ids: HashSet<String> = HashSet::new();

    if let Ok(file) = File::open(path) {
        let reader = BufReader::with_capacity(64 * 1024, file);
        for line_res in reader.lines() {
            let line = match line_res {
                Ok(l) => l,
                Err(_) => continue,
            };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let e: Value = match serde_json::from_str(trimmed) {
                Ok(v) => v,
                Err(_) => continue,
            };
            let obj = match e.as_object() {
                Some(o) => o,
                None => continue,
            };
            let t = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
            if !sub && matches!(t, "custom-title" | "summary" | "ai-title") {
                for k in ["customTitle", "title", "aiTitle", "summary"] {
                    if let Some(s) = obj.get(k).and_then(|v| v.as_str()) {
                        let st = s.trim();
                        if !st.is_empty() {
                            title = Some(st.to_string());
                        }
                    }
                }
                continue;
            }
            if !matches!(t, "user" | "assistant" | "attachment" | "system") {
                continue;
            }
            if !sub
                && obj
                    .get("isSidechain")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
            {
                continue;
            }
            let q = match obj
                .get("timestamp")
                .and_then(|v| v.as_str())
                .and_then(parse_ts)
            {
                Some(dt) => dt,
                None => continue,
            };
            let d = q.format("%Y-%m-%d").to_string();
            let hr = q.hour() as usize;
            let hk = format!("{} {:02}", d, hr);
            let ts_sec = q.timestamp();
            let day_rec = days.entry(d).or_default();
            if !sub {
                if first.is_none() {
                    first = Some(ts_sec);
                    day_rec.s += 1;
                    day_rec.h[hr] += 1;
                }
                last = Some(ts_sec);
                day_rec.m += 1;
                hours.entry(hk.clone()).or_default().m += 1;
                *slots.entry(ts_sec.div_euclid(600)).or_insert(0) += 1;
            }
            if t == "assistant" {
                if let Some(m) = obj.get("message").and_then(|v| v.as_object()) {
                    if let Some(arr) = m.get("content").and_then(|v| v.as_array()) {
                        let tc = arr
                            .iter()
                            .filter(|x| {
                                x.as_object()
                                    .and_then(|o| o.get("type"))
                                    .and_then(|v| v.as_str())
                                    == Some("tool_use")
                            })
                            .count() as u64;
                        day_rec.t += tc;
                    }
                    let model = m
                        .get("model")
                        .and_then(|v| v.as_str())
                        .unwrap_or("unknown");
                    if model != "<synthetic>" {
                        if model != "unknown" {
                            last_model = Some(model.to_string());
                        }
                        if let Some(u) = m.get("usage").and_then(|v| v.as_object()) {
                            let v = [
                                u.get("input_tokens").and_then(|x| x.as_u64()).unwrap_or(0),
                                u.get("output_tokens").and_then(|x| x.as_u64()).unwrap_or(0),
                                u.get("cache_read_input_tokens")
                                    .and_then(|x| x.as_u64())
                                    .unwrap_or(0),
                                u.get("cache_creation_input_tokens")
                                    .and_then(|x| x.as_u64())
                                    .unwrap_or(0),
                            ];
                            let tt: u64 = v.iter().sum();
                            day_rec.tok += tt;
                            *day_rec.bm.entry(model.to_string()).or_insert(0) += tt;
                            let eu = day_rec.u.entry(model.to_string()).or_insert([0; 4]);
                            for i in 0..4 {
                                eu[i] += v[i];
                            }
                            let hrec = hours.entry(hk).or_default();
                            *hrec.bm.entry(model.to_string()).or_insert(0) += tt;
                            let mid = m.get("id").and_then(|x| x.as_str());
                            let is_dup = mid.map(|id| seen_ids.contains(id)).unwrap_or(false);
                            if !is_dup {
                                if let Some(pr) = get_price(model) {
                                    let cost = (v[0] as f64 * pr[0]
                                        + v[1] as f64 * pr[1]
                                        + v[2] as f64 * pr[2]
                                        + v[3] as f64 * pr[3])
                                        / 1e6;
                                    let sv = v[2] as f64 * (pr[0] - pr[2]) / 1e6;
                                    day_rec.c += cost;
                                    day_rec.sv += sv;
                                    *day_rec.cm.entry(model.to_string()).or_insert(0.0) += cost;
                                    *hrec.cm.entry(model.to_string()).or_insert(0.0) += cost;
                                }
                            }
                            if let Some(id) = mid {
                                seen_ids.insert(id.to_string());
                            }
                        }
                    }
                }
            }
        }
    }

    FileCacheEntry {
        src: "claude".to_string(),
        sub,
        sig,
        offset: sig.1,
        title,
        first,
        last,
        last_model,
        days,
        hours,
        slots,
    }
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn scan_ag(
    path: &Path,
    sub: bool,
    title: Option<String>,
    sig: (u64, u64),
    prev: Option<&FileCacheEntry>,
) -> FileCacheEntry {
    let can_inc = prev
        .map(|p| p.src == "ag" && p.sub == sub && p.offset <= sig.1)
        .unwrap_or(false);

    let mut entry = if can_inc {
        let mut cloned = prev.unwrap().clone();
        cloned.sig = sig;
        if title.is_some() {
            cloned.title = title;
        }
        cloned
    } else {
        FileCacheEntry {
            src: "ag".to_string(),
            sub,
            sig,
            offset: 0,
            title,
            first: None,
            last: None,
            last_model: None,
            days: HashMap::new(),
            hours: HashMap::new(),
            slots: HashMap::new(),
        }
    };

    let mut raw = Vec::new();
    if let Ok(mut fh) = File::open(path) {
        if fh.seek(SeekFrom::Start(entry.offset)).is_ok() {
            let _ = fh.read_to_end(&mut raw);
        }
    }

    // Only parse complete newline-terminated lines so concurrent live writes are never double-counted
    let nl_pos = raw.iter().rposition(|&b| b == b'\n');
    let chunk: &[u8] = match nl_pos {
        Some(pos) => {
            entry.offset += (pos + 1) as u64;
            &raw[..=pos]
        }
        None => &[],
    };

    for bline in chunk.split(|&b| b == b'\n') {
        if bline.is_empty() {
            continue;
        }
        if contains_bytes(bline, b"\"GENERIC\"")
            && !contains_bytes(bline, b"\"input_tokens\"")
            && !contains_bytes(bline, b"\"output_tokens\"")
        {
            continue;
        }
        let e: Value = match serde_json::from_slice(bline) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let obj = match e.as_object() {
            Some(o) => o,
            None => continue,
        };
        let t = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let q = match obj
            .get("created_at")
            .and_then(|v| v.as_str())
            .and_then(parse_ts)
        {
            Some(dt) => dt,
            None => continue,
        };
        let d = q.format("%Y-%m-%d").to_string();
        let hr = q.hour() as usize;
        let hk = format!("{} {:02}", d, hr);
        let ts_sec = q.timestamp();
        let day_rec = entry.days.entry(d).or_default();

        if !sub && matches!(t, "USER_INPUT" | "PLANNER_RESPONSE") {
            if entry.first.is_none() {
                entry.first = Some(ts_sec);
                day_rec.s += 1;
                day_rec.h[hr] += 1;
            }
            if entry.last.map(|l| ts_sec > l).unwrap_or(true) {
                entry.last = Some(ts_sec);
            }
            day_rec.m += 1;
            entry.hours.entry(hk.clone()).or_default().m += 1;
            *entry.slots.entry(ts_sec.div_euclid(600)).or_insert(0) += 1;
        }

        if t == "PLANNER_RESPONSE" {
            if let Some(arr) = obj.get("tool_calls").and_then(|v| v.as_array()) {
                day_rec.t += arr.len() as u64;
            }
        }

        let raw_m = obj
            .get("model")
            .and_then(|v| v.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty());
        if let Some(rm) = raw_m {
            if rm != "MODEL_PLACEHOLDER_M535" {
                entry.last_model = Some(rm.to_string());
            }
        }

        let has_tok = obj.get("input_tokens").and_then(|v| v.as_u64()).is_some()
            || obj.get("output_tokens").and_then(|v| v.as_u64()).is_some()
            || obj
                .get("cache_read_tokens")
                .and_then(|v| v.as_u64())
                .is_some();
        if has_tok {
            let v = [
                obj.get("input_tokens").and_then(|x| x.as_u64()).unwrap_or(0),
                obj.get("output_tokens").and_then(|x| x.as_u64()).unwrap_or(0),
                obj.get("cache_read_tokens")
                    .and_then(|x| x.as_u64())
                    .unwrap_or(0),
                0u64,
            ];
            let tt = v[0] + v[1] + v[2];
            if tt > 0 {
                let mut model = raw_m
                    .map(|s| s.to_string())
                    .or_else(|| entry.last_model.clone())
                    .unwrap_or_else(|| "gemini-4-neon-xhigh".to_string());
                if model == "MODEL_PLACEHOLDER_M535" {
                    model = entry
                        .last_model
                        .clone()
                        .unwrap_or_else(|| "gemini-4-neon-xhigh".to_string());
                }
                day_rec.tok += tt;
                *day_rec.bm.entry(model.clone()).or_insert(0) += tt;
                let eu = day_rec.u.entry(model.clone()).or_insert([0; 4]);
                for i in 0..4 {
                    eu[i] += v[i];
                }
                let hrec = entry.hours.entry(hk).or_default();
                *hrec.bm.entry(model.clone()).or_insert(0) += tt;
                if let Some(pr) = get_price(&model) {
                    let cost = (v[0] as f64 * pr[0]
                        + v[1] as f64 * pr[1]
                        + v[2] as f64 * pr[2]
                        + v[3] as f64 * pr[3])
                        / 1e6;
                    let sv = v[2] as f64 * (pr[0] - pr[2]) / 1e6;
                    day_rec.c += cost;
                    day_rec.sv += sv;
                    *day_rec.cm.entry(model.clone()).or_insert(0.0) += cost;
                    *hrec.cm.entry(model.clone()).or_insert(0.0) += cost;
                }
            }
        }
    }

    entry
}

fn collect_claude_files(root: &Path, items: &mut Vec<WorkItem>) {
    let projs = match fs::read_dir(root) {
        Ok(d) => d,
        Err(_) => return,
    };
    for proj in projs.flatten() {
        let pd = proj.path();
        if !pd.is_dir() {
            continue;
        }
        if let Ok(entries) = fs::read_dir(&pd) {
            for ent in entries.flatten() {
                let p = ent.path();
                if p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("jsonl") {
                    if let Some(sig) = file_sig(&p) {
                        items.push(WorkItem {
                            path_str: p.to_string_lossy().into_owned(),
                            path: p,
                            src: "claude",
                            sub: false,
                            title: None,
                            running: false,
                            sig,
                        });
                    }
                } else if p.is_dir() {
                    let sd = p.join("subagents");
                    if sd.is_dir() {
                        if let Ok(sfiles) = fs::read_dir(&sd) {
                            for sf in sfiles.flatten() {
                                let sp = sf.path();
                                let fname = sf.file_name();
                                let fs_str = fname.to_string_lossy();
                                if sp.is_file()
                                    && fs_str.starts_with("agent-")
                                    && fs_str.ends_with(".jsonl")
                                {
                                    if let Some(sig) = file_sig(&sp) {
                                        items.push(WorkItem {
                                            path_str: sp.to_string_lossy().into_owned(),
                                            path: sp,
                                            src: "claude",
                                            sub: true,
                                            title: None,
                                            running: false,
                                            sig,
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn collect_ag_files(
    ag_root: &Path,
    ag_meta: &HashMap<String, AgMetaItem>,
    items: &mut Vec<WorkItem>,
) {
    let dirs = match fs::read_dir(ag_root) {
        Ok(d) => d,
        Err(_) => return,
    };
    for ent in dirs.flatten() {
        let cid = ent.file_name().to_string_lossy().into_owned();
        let tp = ent
            .path()
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        if tp.is_file() {
            if let Some(sig) = file_sig(&tp) {
                let m = ag_meta.get(&cid);
                let sub = m.and_then(|x| x.sub).unwrap_or(false);
                let running = m.and_then(|x| x.running).unwrap_or(false);
                let short_id = if cid.len() >= 8 { &cid[..8] } else { &cid };
                let title = m
                    .and_then(|x| x.title.clone())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| format!("AG {}", short_id));
                items.push(WorkItem {
                    path_str: tp.to_string_lossy().into_owned(),
                    path: tp,
                    src: "ag",
                    sub,
                    title: Some(title),
                    running,
                    sig,
                });
            }
        }
    }
}

#[derive(Serialize)]
struct OutDay {
    d: String,
    s: u64,
    m: u64,
    t: u64,
    tok: u64,
    c: f64,
    sv: f64,
    cm: HashMap<String, f64>,
    bm: HashMap<String, u64>,
    u: HashMap<String, [u64; 4]>,
    h: [u64; 24],
    p: u64,
    src: HashMap<String, u64>,
}

#[derive(Serialize)]
struct OutLane {
    t: String,
    s: Vec<i64>,
    src: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OutTopChat {
    t: String,
    src: String,
    tok: u64,
    today_tok: u64,
    m: String,
    live: bool,
}

#[derive(Serialize)]
struct OutRecord {
    n: u64,
    at: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OutPayload {
    today: String,
    computed: String,
    ts: i64,
    engine: String,
    rust_ms: u128,
    rescanned: usize,
    files: usize,
    changed: bool,
    days: Vec<OutDay>,
    todayh: Vec<HourRec>,
    lanes: Vec<OutLane>,
    today_conc: Vec<u64>,
    now_idx: i64,
    running: u64,
    record: OutRecord,
    longest_h: f64,
    active_h: f64,
    agents: u64,
    src_tok: HashMap<String, u64>,
    src_today_tok: HashMap<String, u64>,
    top_chats: Vec<OutTopChat>,
}

fn local_day_start_timestamp(now: DateTime<Local>) -> i64 {
    let naive = now.date_naive().and_hms_opt(0, 0, 0).unwrap();
    Local
        .from_local_datetime(&naive)
        .earliest()
        .or_else(|| Local.from_local_datetime(&naive).latest())
        .map(|dt| dt.timestamp())
        .unwrap_or_else(|| now.timestamp())
}

fn main() {
    let t0 = Instant::now();
    let args: Vec<String> = env::args().collect();
    let mut claude_root = String::new();
    let mut ag_root = String::new();
    let mut ag_meta_path = String::new();
    let mut cache_path = String::new();
    let mut out_json = String::new();

    let mut i = 1;
    while i + 1 < args.len() {
        match args[i].as_str() {
            "--claude-root" => claude_root = args[i + 1].clone(),
            "--ag-root" => ag_root = args[i + 1].clone(),
            "--ag-meta" => ag_meta_path = args[i + 1].clone(),
            "--cache" => cache_path = args[i + 1].clone(),
            "--out-json" => out_json = args[i + 1].clone(),
            _ => {}
        }
        i += 2;
    }

    let ag_meta: HashMap<String, AgMetaItem> = if !ag_meta_path.is_empty() {
        fs::read_to_string(&ag_meta_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    } else {
        HashMap::new()
    };

    let old_cache: DiskCache = if !cache_path.is_empty() {
        fs::read_to_string(&cache_path)
            .ok()
            .and_then(|s| serde_json::from_str::<DiskCache>(&s).ok())
            .filter(|c| c.version == CACHE_VERSION)
            .unwrap_or_default()
    } else {
        DiskCache::default()
    };

    let mut work: Vec<WorkItem> = Vec::with_capacity(2048);
    if !claude_root.is_empty() {
        collect_claude_files(Path::new(&claude_root), &mut work);
    }
    if !ag_root.is_empty() {
        collect_ag_files(Path::new(&ag_root), &ag_meta, &mut work);
    }

    let mut ag_running_paths: HashSet<String> = HashSet::new();
    for w in &work {
        if w.src == "ag" && w.running && !w.sub {
            ag_running_paths.insert(w.path_str.clone());
        }
    }

    let results: Vec<(String, FileCacheEntry, bool)> = work
        .par_iter()
        .map(|w| {
            let prev = old_cache.files.get(&w.path_str);
            if let Some(p) = prev {
                if p.sig == w.sig && p.sub == w.sub {
                    let mut keep = p.clone();
                    if w.src == "ag" && w.title.is_some() {
                        keep.title = w.title.clone();
                    }
                    return (w.path_str.clone(), keep, false);
                }
            }
            let entry = if w.src == "claude" {
                scan_claude(&w.path, w.sub, w.sig)
            } else {
                scan_ag(&w.path, w.sub, w.title.clone(), w.sig, prev)
            };
            (w.path_str.clone(), entry, true)
        })
        .collect();

    let mut rescanned = 0usize;
    let mut fresh_files: HashMap<String, FileCacheEntry> = HashMap::with_capacity(results.len());
    for (k, v, did_scan) in results {
        if did_scan {
            rescanned += 1;
        }
        fresh_files.insert(k, v);
    }
    let changed = rescanned > 0 || fresh_files.len() != old_cache.files.len();

    if changed && !cache_path.is_empty() {
        if let Some(parent) = Path::new(&cache_path).parent() {
            let _ = fs::create_dir_all(parent);
        }
        let disk = DiskCache {
            version: CACHE_VERSION,
            files: fresh_files.clone(),
        };
        let tmp = format!("{}.tmp", cache_path);
        if let Ok(mut f) = File::create(&tmp) {
            if serde_json::to_writer(&mut f, &disk).is_ok() {
                let _ = f.flush();
                let _ = fs::rename(&tmp, &cache_path);
            }
        }
    }

    let now_utc = Utc::now();
    let now = Local::now();
    let today = now.format("%Y-%m-%d").to_string();
    let t_start = local_day_start_timestamp(now).div_euclid(600);
    let nowslot = now.timestamp().div_euclid(600);

    let mut days_map: BTreeMap<String, (DayRec, HashMap<String, u64>)> = BTreeMap::new();
    let mut todayh: Vec<HourRec> = (0..24).map(|_| HourRec::default()).collect();
    let mut slot_sess: HashMap<i64, u64> = HashMap::new();
    let mut lanes: Vec<OutLane> = Vec::new();
    let mut top_chats: Vec<OutTopChat> = Vec::new();
    let mut longest: f64 = 0.0;
    let mut agents: u64 = 0;
    let mut running: u64 = 0;
    let mut src_tok: HashMap<String, u64> = HashMap::new();
    src_tok.insert("ag".to_string(), 0);
    src_tok.insert("claude".to_string(), 0);
    let mut src_today_tok: HashMap<String, u64> = HashMap::new();
    src_today_tok.insert("ag".to_string(), 0);
    src_today_tok.insert("claude".to_string(), 0);

    for (p, r) in &fresh_files {
        if r.sub {
            agents += 1;
        }
        let mut chat_all_tok = 0u64;
        let mut chat_today_tok = 0u64;
        for (d, x) in &r.days {
            chat_all_tok += x.tok;
            if d == &today {
                chat_today_tok += x.tok;
            }
            let (dr, dsrc) = days_map
                .entry(d.clone())
                .or_insert_with(|| (DayRec::default(), HashMap::new()));
            dr.s += x.s;
            dr.m += x.m;
            dr.t += x.t;
            dr.tok += x.tok;
            dr.c += x.c;
            dr.sv += x.sv;
            *dsrc.entry(r.src.clone()).or_insert(0) += x.tok;
            *src_tok.entry(r.src.clone()).or_insert(0) += x.tok;
            if d == &today {
                *src_today_tok.entry(r.src.clone()).or_insert(0) += x.tok;
            }
            for (m, v) in &x.cm {
                *dr.cm.entry(m.clone()).or_insert(0.0) += v;
            }
            for (m, v) in &x.bm {
                *dr.bm.entry(m.clone()).or_insert(0) += v;
            }
            for (m, v) in &x.u {
                let eu = dr.u.entry(m.clone()).or_insert([0; 4]);
                for k in 0..4 {
                    eu[k] += v[k];
                }
            }
            for k in 0..24 {
                dr.h[k] += x.h[k];
            }
        }

        for (hk, x) in &r.hours {
            if hk.len() >= 13 && &hk[..10] == today.as_str() {
                if let Ok(hr) = hk[11..13].parse::<usize>() {
                    if hr < 24 {
                        todayh[hr].m += x.m;
                        for (m, v) in &x.bm {
                            *todayh[hr].bm.entry(m.clone()).or_insert(0) += v;
                        }
                        for (m, v) in &x.cm {
                            *todayh[hr].cm.entry(m.clone()).or_insert(0.0) += v;
                        }
                    }
                }
            }
        }

        if !r.sub && r.first.is_some() {
            let mut is_live = ag_running_paths.contains(p);
            let mut act: Vec<i64> = Vec::new();
            for &k in r.slots.keys() {
                *slot_sess.entry(k).or_insert(0) += 1;
                if k >= t_start && k < t_start + 144 {
                    act.push(k - t_start);
                }
                if k >= nowslot - 1 {
                    is_live = true;
                }
            }
            if let (Some(f), Some(l)) = (r.first, r.last) {
                let dur = (l - f) as f64;
                if dur > longest {
                    longest = dur;
                }
            }
            if !act.is_empty() {
                act.sort_unstable();
                lanes.push(OutLane {
                    t: r.title
                        .clone()
                        .unwrap_or_else(|| "Untitled session".to_string()),
                    s: act,
                    src: r.src.clone(),
                });
            }
            if is_live {
                running += 1;
            }
            if chat_all_tok > 0 {
                top_chats.push(OutTopChat {
                    t: r.title
                        .clone()
                        .unwrap_or_else(|| "Untitled session".to_string()),
                    src: r.src.clone(),
                    tok: chat_all_tok,
                    today_tok: chat_today_tok,
                    m: r.last_model.clone().unwrap_or_default(),
                    live: is_live,
                });
            }
        }
    }

    lanes.sort_by_key(|l| l.s.first().copied().unwrap_or(0));
    top_chats.sort_by(|a, b| b.today_tok.cmp(&a.today_tok).then(b.tok.cmp(&a.tok)));
    top_chats.truncate(8);

    let mut maxpar: HashMap<String, u64> = HashMap::new();
    let mut best_slot = nowslot;
    let mut best_n = 0u64;
    for (&k, &n) in &slot_sess {
        if n > best_n {
            best_n = n;
            best_slot = k;
        }
        if let Some(dt) = DateTime::from_timestamp(k * 600, 0) {
            let d = dt.with_timezone(&Local).format("%Y-%m-%d").to_string();
            let e = maxpar.entry(d).or_insert(0);
            if n > *e {
                *e = n;
            }
        }
    }

    let best_at = DateTime::from_timestamp(best_slot * 600, 0)
        .map(|dt| {
            dt.with_timezone(&Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| now.format("%Y-%m-%d %H:%M").to_string());

    let out_days: Vec<OutDay> = days_map
        .into_iter()
        .map(|(d, (dr, dsrc))| {
            let p = *maxpar.get(&d).unwrap_or(&0);
            OutDay {
                d,
                s: dr.s,
                m: dr.m,
                t: dr.t,
                tok: dr.tok,
                c: dr.c,
                sv: dr.sv,
                cm: dr.cm,
                bm: dr.bm,
                u: dr.u,
                h: dr.h,
                p,
                src: dsrc,
            }
        })
        .collect();

    let today_conc: Vec<u64> = (0..144)
        .map(|idx| *slot_sess.get(&(t_start + idx)).unwrap_or(&0))
        .collect();

    let payload = OutPayload {
        today,
        computed: now.format("%Y-%m-%d %H:%M:%S").to_string(),
        ts: now_utc.timestamp(),
        engine: "rust+py".to_string(),
        rust_ms: t0.elapsed().as_millis(),
        rescanned,
        files: fresh_files.len(),
        changed,
        days: out_days,
        todayh,
        lanes,
        today_conc,
        now_idx: nowslot - t_start,
        running,
        record: OutRecord {
            n: best_n,
            at: best_at,
        },
        longest_h: (longest / 360.0).round() / 10.0,
        active_h: ((slot_sess.len() as f64) / 0.6).round() / 10.0,
        agents,
        src_tok,
        src_today_tok,
        top_chats,
    };

    let json_bytes = serde_json::to_vec(&payload).expect("serialize payload");
    if !out_json.is_empty() {
        let tmp = format!("{}.tmp", out_json);
        fs::write(&tmp, &json_bytes).expect("write out_json");
        fs::rename(&tmp, &out_json).expect("rename out_json");
    } else {
        let _ = std::io::stdout().write_all(&json_bytes);
    }
}
