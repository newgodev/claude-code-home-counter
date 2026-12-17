#!/usr/bin/env python3
"""
stushower -- unified local usage stats board for Claude Code & Google Antigravity,
built entirely from the transcripts already on your machine. Nothing is uploaded anywhere.

Hybrid architecture: HTML + optional Rust multi-core engine (7x faster) + lightweight Python.
Works immediately with pure Python; compile `rust/` with `cargo build --release` to auto-enable
multi-core Rust scanning.

Usage:
  python stushower.py              build board.html + stats-data.js next to this script
  python stushower.py --out DIR    write the two files into DIR instead
  python stushower.py --watch 60   keep rebuilding every 60 seconds (the board auto-refreshes)
  python stushower.py --no-rust    force built-in pure-Python scanner
"""
import argparse
import collections
import datetime
import hashlib
import json
import os
import sqlite3
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
TEMPLATE = os.path.join(HERE, "template.html")
DEFAULT_CLAUDE_ROOT = os.path.expanduser(os.path.join("~", ".claude", "projects"))
DEFAULT_AG_ROOT = os.path.expanduser(os.path.join("~", ".gemini", "antigravity", "brain"))
DEFAULT_AG_DB = os.path.expanduser(os.path.join("~", ".gemini", "antigravity", "conversation_summaries.db"))

JE = {"user", "assistant", "attachment", "system"}
LOCAL = datetime.datetime.now().astimezone().tzinfo
KEYS = ("input_tokens", "output_tokens", "cache_read_input_tokens", "cache_creation_input_tokens")

# USD per 1,000,000 tokens: (input, output, cache read, cache write).
# Approximate public list prices. Unknown models are still counted for tokens, just not priced.
PRICE = {
    "claude-opus-5": (5.0, 25.0, 0.5, 6.25),
    "claude-opus-5-5": (4.0, 20.0, 0.2, 5.0),
    "claude-opus-5-5-high": (4.0, 20.0, 0.2, 5.0),
    "claude-opus-4-8": (5.0, 25.0, 0.5, 6.25),
    "claude-opus-4-7": (5.0, 25.0, 0.5, 6.25),
    "claude-opus-4-6": (5.0, 25.0, 0.5, 6.25),
    "claude-opus-4-1": (15.0, 75.0, 1.5, 18.75),
    "claude-opus-4": (15.0, 75.0, 1.5, 18.75),
    "claude-sonnet-5-5": (2.0, 10.0, 0.2, 2.5),
    "claude-sonnet-5-5-high": (2.0, 10.0, 0.2, 2.5),
    "claude-sonnet-5": (2.0, 10.0, 0.2, 2.5),
    "claude-sonnet-4-6": (3.0, 15.0, 0.3, 3.75),
    "claude-sonnet-4-5": (3.0, 15.0, 0.3, 3.75),
    "claude-sonnet-4": (3.0, 15.0, 0.3, 3.75),
    "claude-3-7-sonnet": (3.0, 15.0, 0.3, 3.75),
    "claude-fable-5-1": (10.0, 50.0, 0.25, 12.5),
    "claude-fable-5": (10.0, 50.0, 1.0, 12.5),
    "claude-haiku-4-5": (1.0, 5.0, 0.1, 1.25),
    "claude-3-5-haiku": (0.8, 4.0, 0.08, 1.0),
    "gemini-4-neon-xhigh": (2.0, 12.0, 0.2, 2.5),
    "gemini-4-neon-high": (2.0, 12.0, 0.2, 2.5),
    "gemini-4-carbon-high": (5.0, 25.0, 0.5, 6.25),
    "gemini-4-hydrogen-xhigh": (1.25, 10.0, 0.125, 1.5),
    "gemini-4-hydrogen-tiered-high": (0.5, 3.0, 0.05, 0.6),
    "gemini-4-hydrogen-tiered-xhigh": (0.5, 3.0, 0.05, 0.6),
}
CACHE_VERSION = 2


def get_price(model):
    if model in PRICE:
        return PRICE[model]
    m = (model or "").lower()
    if "carbon" in m:
        return (5.0, 25.0, 0.5, 6.25)
    if "neon" in m or "pro" in m:
        return (2.0, 12.0, 0.2, 2.5)
    if "hydrogen" in m or "flash" in m:
        return (0.5, 3.0, 0.05, 0.6)
    if "fable" in m:
        return (10.0, 50.0, 0.25, 12.5)
    if "opus" in m:
        return (4.0, 20.0, 0.2, 5.0)
    if "sonnet" in m:
        return (2.0, 10.0, 0.2, 2.5)
    if "haiku" in m:
        return (1.0, 5.0, 0.1, 1.25)
    return None


def find_rust_bin():
    names = ["stushower-core.exe", "stushower-core", "counter-core.exe", "counter-core", "ngstats-core.exe", "ngstats-core"]
    roots = [
        os.path.join(HERE, "rust", "target", "release"),
        HERE,
    ]
    for root in roots:
        for name in names:
            p = os.path.join(root, name)
            if os.path.isfile(p):
                return p
    return None


def export_ag_meta(ag_db, meta_path=None):
    meta = {}
    if ag_db and os.path.isfile(ag_db):
        try:
            uri = "file:" + ag_db.replace("\\", "/") + "?mode=ro"
            con = sqlite3.connect(uri, uri=True, timeout=1.5)
            cur = con.cursor()
            parents = set()
            try:
                for cid, pid in cur.execute("SELECT conversation_id, parent_id FROM conversation_parents"):
                    if pid:
                        parents.add(cid)
            except Exception:
                pass
            for cid, title, pid, depth, status in cur.execute(
                "SELECT conversation_id, title, parent_conversation_id, nesting_depth, status "
                "FROM conversation_summaries"
            ):
                meta[cid] = {
                    "title": (title or "").strip() or ("AG " + cid[:8]),
                    "sub": bool(pid) or (depth or 0) > 0 or (cid in parents),
                    "running": "RUNNING" in str(status or "").upper(),
                }
            con.close()
        except Exception:
            pass
    if meta_path:
        os.makedirs(os.path.dirname(meta_path), exist_ok=True)
        tmp = meta_path + ".tmp"
        with open(tmp, "w", encoding="utf-8") as f:
            json.dump(meta, f, separators=(",", ":"))
        os.replace(tmp, meta_path)
    return meta


def parse_ts(ts):
    try:
        return datetime.datetime.fromisoformat(str(ts).replace("Z", "+00:00")).astimezone(LOCAL)
    except Exception:
        return None


def list_claude_files(claude_root):
    out = []
    if not claude_root or not os.path.isdir(claude_root):
        return out
    for proj in os.listdir(claude_root):
        pd = os.path.join(claude_root, proj)
        if not os.path.isdir(pd):
            continue
        for name in os.listdir(pd):
            p = os.path.join(pd, name)
            if os.path.isfile(p) and name.endswith(".jsonl"):
                out.append((p, False))
            elif os.path.isdir(p):
                sd = os.path.join(p, "subagents")
                if os.path.isdir(sd):
                    out += [
                        (os.path.join(sd, a), True)
                        for a in os.listdir(sd)
                        if a.startswith("agent-") and a.endswith(".jsonl")
                    ]
    return out


def list_ag_files(ag_root, ag_meta):
    out = []
    if not ag_root or not os.path.isdir(ag_root):
        return out
    for cid in os.listdir(ag_root):
        tp = os.path.join(ag_root, cid, ".system_generated", "logs", "transcript.jsonl")
        if os.path.isfile(tp):
            m = ag_meta.get(cid) or {}
            title = (m.get("title") or "").strip() or ("AG " + cid[:8])
            out.append((tp, bool(m.get("sub", False)), title, bool(m.get("running", False))))
    return out


def scan_claude(path, sub):
    days, hours = {}, {}
    slots = collections.Counter()
    title = None
    first = last = None
    last_model = None
    seen_ids = set()

    def day(d):
        if d not in days:
            days[d] = {
                "s": 0, "m": 0, "t": 0, "tok": 0, "c": 0.0, "sv": 0.0,
                "cm": {}, "bm": {}, "u": {}, "h": [0] * 24,
            }
        return days[d]

    with open(path, "r", encoding="utf-8", errors="replace") as fh:
        for line in fh:
            line = line.strip()
            if not line:
                continue
            try:
                e = json.loads(line)
            except Exception:
                continue
            if not isinstance(e, dict):
                continue
            t = e.get("type")
            if not sub and t in ("custom-title", "summary", "ai-title"):
                for k in ("customTitle", "title", "aiTitle", "summary"):
                    if isinstance(e.get(k), str) and e[k].strip():
                        title = e[k].strip()
                continue
            if t not in JE or (not sub and e.get("isSidechain")):
                continue
            q = parse_ts(e.get("timestamp"))
            if q is None:
                continue
            d = q.date().isoformat()
            hh = d + " %02d" % q.hour
            D = day(d)
            if not sub:
                if first is None:
                    first = q
                    D["s"] += 1
                    D["h"][q.hour] += 1
                last = q
                D["m"] += 1
                H = hours.setdefault(hh, {"m": 0, "bm": {}, "cm": {}})
                H["m"] += 1
                slots[int(q.timestamp() // 600)] += 1
            if t == "assistant" and isinstance(e.get("message"), dict):
                m = e["message"]
                c = m.get("content")
                if isinstance(c, list):
                    D["t"] += sum(1 for x in c if isinstance(x, dict) and x.get("type") == "tool_use")
                u = m.get("usage")
                model = m.get("model") or "unknown"
                if model != "<synthetic>":
                    if model != "unknown":
                        last_model = model
                    if u:
                        v = [int(u.get(k)) if isinstance(u.get(k), (int, float)) else 0 for k in KEYS]
                        tt = sum(v)
                        D["tok"] += tt
                        D["bm"][model] = D["bm"].get(model, 0) + tt
                        U = D["u"].setdefault(model, [0, 0, 0, 0])
                        for i in range(4):
                            U[i] += v[i]
                        H = hours.setdefault(hh, {"m": 0, "bm": {}, "cm": {}})
                        H["bm"][model] = H["bm"].get(model, 0) + tt
                        mid = m.get("id")
                        pr = get_price(model)
                        if pr and not (mid and mid in seen_ids):
                            cost = sum(v[i] * pr[i] for i in range(4)) / 1e6
                            D["c"] += cost
                            D["sv"] += v[2] * (pr[0] - pr[2]) / 1e6
                            D["cm"][model] = D["cm"].get(model, 0.0) + cost
                            H["cm"][model] = H["cm"].get(model, 0.0) + cost
                        if mid:
                            seen_ids.add(mid)
    return {
        "src": "claude",
        "sub": sub,
        "offset": 0,
        "days": days,
        "hours": hours,
        "slots": {str(k): v for k, v in slots.items()},
        "title": title,
        "first": first.isoformat() if first else None,
        "last": last.isoformat() if last else None,
        "last_model": last_model,
    }


def scan_ag(path, sub, title, size, prev=None):
    can_inc = bool(prev and prev.get("src") == "ag" and prev.get("sub") == sub and prev.get("offset", 0) <= size)
    if can_inc:
        entry = {
            "src": "ag",
            "sub": sub,
            "offset": int(prev.get("offset", 0)),
            "days": prev.get("days", {}),
            "hours": prev.get("hours", {}),
            "slots": dict(prev.get("slots", {})),
            "title": title or prev.get("title"),
            "first": prev.get("first"),
            "last": prev.get("last"),
            "last_model": prev.get("last_model"),
        }
    else:
        entry = {
            "src": "ag",
            "sub": sub,
            "offset": 0,
            "days": {},
            "hours": {},
            "slots": {},
            "title": title,
            "first": None,
            "last": None,
            "last_model": None,
        }

    with open(path, "rb") as fh:
        fh.seek(entry["offset"])
        raw = fh.read()

    nl = raw.rfind(b"\n")
    if nl < 0:
        return entry
    entry["offset"] += nl + 1
    chunk = raw[: nl + 1]

    days = entry["days"]
    hours = entry["hours"]
    slots = entry["slots"]

    def day(d):
        if d not in days:
            days[d] = {
                "s": 0, "m": 0, "t": 0, "tok": 0, "c": 0.0, "sv": 0.0,
                "cm": {}, "bm": {}, "u": {}, "h": [0] * 24,
            }
        return days[d]

    for bline in chunk.split(b"\n"):
        if not bline:
            continue
        if b'"GENERIC"' in bline and b'"input_tokens"' not in bline and b'"output_tokens"' not in bline:
            continue
        try:
            e = json.loads(bline.decode("utf-8", "replace"))
        except Exception:
            continue
        if not isinstance(e, dict):
            continue
        q = parse_ts(e.get("created_at"))
        if q is None:
            continue
        t = e.get("type") or ""
        d = q.date().isoformat()
        hh = d + " %02d" % q.hour
        D = day(d)

        if not sub and t in ("USER_INPUT", "PLANNER_RESPONSE"):
            iso = q.isoformat()
            if entry["first"] is None:
                entry["first"] = iso
                D["s"] += 1
                D["h"][q.hour] += 1
            if entry["last"] is None or iso > entry["last"]:
                entry["last"] = iso
            D["m"] += 1
            H = hours.setdefault(hh, {"m": 0, "bm": {}, "cm": {}})
            H["m"] += 1
            sk = str(int(q.timestamp() // 600))
            slots[sk] = slots.get(sk, 0) + 1

        if t == "PLANNER_RESPONSE":
            tc = e.get("tool_calls")
            if isinstance(tc, list):
                D["t"] += len(tc)

        raw_m = (e.get("model") or "").strip() if isinstance(e.get("model"), str) else ""
        if raw_m and raw_m != "MODEL_PLACEHOLDER_M535":
            entry["last_model"] = raw_m

        in_t = e.get("input_tokens")
        out_t = e.get("output_tokens")
        ca_t = e.get("cache_read_tokens")
        if any(isinstance(x, (int, float)) for x in (in_t, out_t, ca_t)):
            v = [
                int(in_t) if isinstance(in_t, (int, float)) else 0,
                int(out_t) if isinstance(out_t, (int, float)) else 0,
                int(ca_t) if isinstance(ca_t, (int, float)) else 0,
                0,
            ]
            tt = v[0] + v[1] + v[2]
            if tt > 0:
                model = raw_m or entry["last_model"] or "gemini-4-neon-xhigh"
                if model == "MODEL_PLACEHOLDER_M535":
                    model = entry["last_model"] or "gemini-4-neon-xhigh"
                D["tok"] += tt
                D["bm"][model] = D["bm"].get(model, 0) + tt
                U = D["u"].setdefault(model, [0, 0, 0, 0])
                for i in range(4):
                    U[i] += v[i]
                H = hours.setdefault(hh, {"m": 0, "bm": {}, "cm": {}})
                H["bm"][model] = H["bm"].get(model, 0) + tt
                pr = get_price(model)
                if pr:
                    cost = sum(v[i] * pr[i] for i in range(4)) / 1e6
                    D["c"] += cost
                    D["sv"] += v[2] * (pr[0] - pr[2]) / 1e6
                    D["cm"][model] = D["cm"].get(model, 0.0) + cost
                    H["cm"][model] = H["cm"].get(model, 0.0) + cost
    return entry


def build_rust(rust_bin, out_dir, claude_root, ag_root, ag_db):
    meta_path = os.path.join(out_dir, ".ag-meta.json")
    cache_path = os.path.join(out_dir, ".counter-cache-rs.json")
    out_json = os.path.join(out_dir, ".counter-out-rs.json")
    export_ag_meta(ag_db, meta_path)
    cmd = [
        rust_bin,
        "--claude-root", claude_root or "",
        "--ag-root", ag_root or "",
        "--ag-meta", meta_path,
        "--cache", cache_path,
        "--out-json", out_json,
    ]
    kwargs = {"capture_output": True, "timeout": 180}
    if os.name == "nt":
        kwargs["creationflags"] = 0x08000000
    r = subprocess.run(cmd, **kwargs)
    if r.returncode != 0:
        err = r.stderr.decode("utf-8", "replace")[:200]
        raise RuntimeError("Rust core exited %d: %s" % (r.returncode, err))
    with open(out_json, "r", encoding="utf-8") as f:
        return json.load(f)


def build_python(out_dir, claude_root, ag_root, ag_db):
    t0 = time.time()
    now = datetime.datetime.now(LOCAL)
    today = now.date().isoformat()
    ag_meta = export_ag_meta(ag_db)
    cache_path = os.path.join(out_dir, ".counter-cache.json")
    try:
        cache = json.load(open(cache_path, encoding="utf-8"))
        if cache.get("__v") != CACHE_VERSION:
            cache = {}
    except Exception:
        cache = {}

    fresh, rescanned = {}, 0
    ag_running = set()

    for p, sub in list_claude_files(claude_root):
        try:
            st = os.stat(p)
        except OSError:
            continue
        sig = [st.st_mtime_ns, st.st_size]
        old = cache.get(p)
        if old and old.get("sig") == sig and old.get("sub") == sub:
            fresh[p] = old
            continue
        try:
            r = scan_claude(p, sub)
        except Exception:
            continue
        r["sig"] = sig
        fresh[p] = r
        rescanned += 1

    for p, sub, title, is_run in list_ag_files(ag_root, ag_meta):
        if is_run and not sub:
            ag_running.add(p)
        try:
            st = os.stat(p)
        except OSError:
            continue
        sig = [st.st_mtime_ns, st.st_size]
        old = cache.get(p)
        if old and old.get("sig") == sig and old.get("sub") == sub:
            if title:
                old["title"] = title
            fresh[p] = old
            continue
        try:
            r = scan_ag(p, sub, title, st.st_size, old)
        except Exception:
            continue
        r["sig"] = sig
        fresh[p] = r
        rescanned += 1

    changed = rescanned > 0 or len(fresh) != (len(cache) - (1 if "__v" in cache else 0))
    if changed:
        try:
            os.makedirs(out_dir, exist_ok=True)
            tmp = cache_path + ".tmp"
            with open(tmp, "w", encoding="utf-8") as f:
                json.dump(dict(fresh, __v=CACHE_VERSION), f, separators=(",", ":"))
            os.replace(tmp, cache_path)
        except Exception:
            pass

    days = {}
    todayh = [{"m": 0, "bm": {}, "cm": {}} for _ in range(24)]
    slot_sess = collections.defaultdict(int)
    lanes, top_chats, longest, agents, running = [], [], 0.0, 0, 0
    src_tok = {"ag": 0, "claude": 0}
    src_today_tok = {"ag": 0, "claude": 0}
    t_start = int(datetime.datetime.fromisoformat(today + "T00:00:00").replace(tzinfo=LOCAL).timestamp() // 600)
    nowslot = int(now.timestamp() // 600)

    for p, r in fresh.items():
        src = r.get("src", "claude")
        if r.get("sub"):
            agents += 1
        chat_all = 0
        chat_today = 0
        for d, x in r["days"].items():
            chat_all += x.get("tok", 0)
            if d == today:
                chat_today += x.get("tok", 0)
            D = days.setdefault(
                d,
                {
                    "d": d, "s": 0, "m": 0, "t": 0, "tok": 0, "c": 0.0, "sv": 0.0,
                    "cm": {}, "bm": {}, "u": {}, "h": [0] * 24, "src": {},
                },
            )
            for k in ("s", "m", "t", "tok", "c", "sv"):
                D[k] += x.get(k, 0)
            D["src"][src] = D["src"].get(src, 0) + x.get("tok", 0)
            src_tok[src] = src_tok.get(src, 0) + x.get("tok", 0)
            if d == today:
                src_today_tok[src] = src_today_tok.get(src, 0) + x.get("tok", 0)
            for m, v in x.get("cm", {}).items():
                D["cm"][m] = D["cm"].get(m, 0.0) + v
            for m, v in x.get("bm", {}).items():
                D["bm"][m] = D["bm"].get(m, 0) + v
            for m, v in x.get("u", {}).items():
                U = D["u"].setdefault(m, [0, 0, 0, 0])
                for i in range(4):
                    U[i] += v[i]
            for i in range(24):
                D["h"][i] += x["h"][i]

        for hh, x in r["hours"].items():
            if hh[:10] == today:
                H = todayh[int(hh[11:13])]
                H["m"] += x.get("m", 0)
                for m, v in x.get("bm", {}).items():
                    H["bm"][m] = H["bm"].get(m, 0) + v
                for m, v in x.get("cm", {}).items():
                    H["cm"][m] = H["cm"].get(m, 0.0) + v

        if not r.get("sub") and r.get("first"):
            is_live = p in ag_running
            s = [int(k) for k in r["slots"]]
            for k in s:
                slot_sess[k] += 1
            dur = (datetime.datetime.fromisoformat(r["last"]) - datetime.datetime.fromisoformat(r["first"])).total_seconds()
            longest = max(longest, dur)
            act = sorted(k - t_start for k in s if t_start <= k < t_start + 144)
            if act:
                lanes.append({"t": r.get("title") or "Untitled session", "s": act, "src": src})
            if any(k >= nowslot - 1 for k in s):
                is_live = True
            if is_live:
                running += 1
            if chat_all > 0:
                top_chats.append({
                    "t": r.get("title") or "Untitled session",
                    "src": src,
                    "tok": chat_all,
                    "todayTok": chat_today,
                    "m": r.get("last_model") or "",
                    "live": is_live,
                })

    lanes.sort(key=lambda l: l["s"][0])
    top_chats.sort(key=lambda c: (c["todayTok"], c["tok"]), reverse=True)
    top_chats = top_chats[:8]

    maxpar = collections.defaultdict(int)
    for k, n in slot_sess.items():
        d = datetime.datetime.fromtimestamp(k * 600, LOCAL).date().isoformat()
        maxpar[d] = max(maxpar[d], n)
    best = max(slot_sess.items(), key=lambda kv: kv[1]) if slot_sess else (nowslot, 0)
    for d, D in days.items():
        D["p"] = maxpar.get(d, 0)

    return {
        "today": today,
        "computed": now.strftime("%Y-%m-%d %H:%M:%S"),
        "ts": int(time.time()),
        "engine": "py",
        "scanMs": int((time.time() - t0) * 1000),
        "rescanned": rescanned,
        "files": len(fresh),
        "changed": changed,
        "days": [days[d] for d in sorted(days)],
        "todayh": todayh,
        "lanes": lanes,
        "todayConc": [slot_sess.get(t_start + i, 0) for i in range(144)],
        "nowIdx": nowslot - t_start,
        "running": running,
        "record": {
            "n": best[1],
            "at": datetime.datetime.fromtimestamp(best[0] * 600, LOCAL).strftime("%Y-%m-%d %H:%M"),
        },
        "longestH": round(longest / 3600, 1),
        "activeH": round(len(slot_sess) / 6, 1),
        "agents": agents,
        "srcTok": src_tok,
        "srcTodayTok": src_today_tok,
        "topChats": top_chats,
    }


def write_board(out_dir, data):
    with open(TEMPLATE, encoding="utf-8") as f:
        tpl = f.read()
    bid = hashlib.sha1(tpl.encode("utf-8")).hexdigest()[:12]
    data["build"] = bid
    blob = json.dumps(data, separators=(",", ":"))
    os.makedirs(out_dir, exist_ok=True)
    for name, content in (
        ("stats-data.js", "window.CCS_UPDATE&&window.CCS_UPDATE(" + blob + ");"),
        ("board.html", tpl.replace("__DATA__", blob).replace("__BUILD__", bid)),
    ):
        path = os.path.join(out_dir, name)
        tmp = path + ".tmp"
        with open(tmp, "w", encoding="utf-8") as f:
            f.write(content)
        os.replace(tmp, path)


def build(out_dir, claude_root=DEFAULT_CLAUDE_ROOT, ag_root=DEFAULT_AG_ROOT, ag_db=DEFAULT_AG_DB, use_rust=True):
    rust_bin = find_rust_bin() if use_rust else None
    if rust_bin:
        data = build_rust(rust_bin, out_dir, claude_root, ag_root, ag_db)
    else:
        data = build_python(out_dir, claude_root, ag_root, ag_db)
    write_board(out_dir, data)
    return int(data.get("rescanned", 0)), int(data.get("files", 0)), data


def main():
    ap = argparse.ArgumentParser(description="stushower -- local Claude Code & Antigravity usage stats board.")
    ap.add_argument("--out", default=HERE, help="output directory (default: next to this script)")
    ap.add_argument("--watch", type=float, default=0, help="rebuild every N seconds (0 = once)")
    ap.add_argument("--no-rust", action="store_true", help="force built-in pure-Python scanner")
    ap.add_argument("--no-open", action="store_true", help="do not open board.html automatically")
    ap.add_argument("--claude-root", default=DEFAULT_CLAUDE_ROOT, help="Claude Code projects directory")
    ap.add_argument("--ag-root", default=DEFAULT_AG_ROOT, help="Google Antigravity brain directory")
    ap.add_argument("--ag-db", default=DEFAULT_AG_DB, help="Google Antigravity conversation_summaries.db")
    a = ap.parse_args()
    out_dir = os.path.abspath(os.path.expanduser(a.out))

    while True:
        t0 = time.time()
        try:
            rescanned, total, data = build(
                out_dir,
                claude_root=os.path.expanduser(a.claude_root),
                ag_root=os.path.expanduser(a.ag_root),
                ag_db=os.path.expanduser(a.ag_db),
                use_rust=not a.no_rust,
            )
            eng = data.get("engine", "py")
            st = data.get("srcTok") or {}
            msg = "built board.html [%s] from %d files (%d rescanned, AG=%d tok, Claude=%d tok) in %.2fs" % (
                eng, total, rescanned, int(st.get("ag", 0)), int(st.get("claude", 0)), time.time() - t0,
            )
        except Exception as e:
            msg = "error: %r" % e
        print(time.strftime("%H:%M:%S"), msg, flush=True)
        if not a.watch:
            board = os.path.join(out_dir, "board.html")
            print("open:", board)
            if not a.no_open:
                try:
                    import webbrowser
                    webbrowser.open("file:///" + board.replace("\\", "/"))
                except Exception:
                    pass
            return
        time.sleep(max(5, a.watch))


if __name__ == "__main__":
    main()
