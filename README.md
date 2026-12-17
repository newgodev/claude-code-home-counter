# claude-code-home-counter

Your own local usage stats board for **Claude Code** and **Google Antigravity** — sessions, messages,
tokens (`in / cache / out`), estimated API value, a 26-week dual-hue heatmap, live "running now"
lanes, and per-model breakdown. Built entirely from the transcripts already on your machine.
**Nothing is ever uploaded.**

**[Live Interactive Demo](https://newgodev.github.io/claude-code-home-counter/)**

![demo](docs/demo.jpg)

A single self-contained HTML card powered by a hybrid **HTML + Rust + Python** pipeline. Works out
of the box with pure Python, and automatically accelerates with the multi-core Rust scanner when
compiled. Open it in any browser, keep it on a second monitor, or let it live-refresh while you work.

## What it shows

- **Source Filter (`All` / `Antigravity` / `Claude`)** — inspect Google Antigravity (`Gemini 4 Neon / Carbon / Hydrogen` + AG Claude) and Claude Code together or separately, with distinct cool-cyan and warm-coral palettes.
- **Overview** — Sessions (with live running count), Messages (with tool calls), Total tokens (`in / cache / out`), Cache saved, API value, Favorite model, a 182-day heatmap, Top Active Sessions, and a rotating one-liner.
- **Models** — stacked daily (or hourly for Today) chart in tokens or money, source split totals, and a per-model breakdown with input / cache-read / output tokens and share.
- **Parallel** — live concurrent sessions running at once, today as dual-color lanes and over time as bars, with your all-time record.
- **Ranges & Deep Links** — `All` / `30d` / `7d` / `Today`, plus URL hashes like `#models&today&ag` or `#overview&cur=USD`.
- **Currency** — click a money tile to flip between USD and your local currency, auto-detected from your time zone with browser language fallback (27 currencies, all in Anthropic-supported regions; anywhere else shows USD). Rates are an editable snapshot in `template.html`.

## Quick start (zero dependencies)

```bash
git clone https://github.com/newgodev/claude-code-home-counter
cd claude-code-home-counter
python counter.py
```

That writes `board.html` + `stats-data.js` next to `counter.py` and opens `board.html`.

Keep it live (the page polls `stats-data.js` every 15s automatically):

```bash
python counter.py --watch 60
```

Or schedule `python /path/to/counter.py --no-open` every minute with cron / Task Scheduler.

## Optional: Enable the Rust Multi-Core Engine (~7× faster)

If you have thousands of transcripts or gigabytes of logs, compile the included Rust core once:

```bash
cd rust
cargo build --release
```

`counter.py` automatically detects `rust/target/release/counter-core` (or `.exe`) and switches to
`Rust+Py` mode — scanning across all CPU cores with Rayon and incrementally reading Antigravity
transcripts from the last committed newline byte offset. Pass `--no-rust` anytime to force the
built-in pure-Python scanner.

## Let your AI coding agent set it up for you

Paste this to Claude Code or Antigravity, and it will do the whole thing:

```
Set up claude-code-home-counter for me:
1. git clone https://github.com/newgodev/claude-code-home-counter
2. (Optional, if cargo is installed) cd claude-code-home-counter/rust && cargo build --release
3. Run: python claude-code-home-counter/counter.py
   (it reads my local ~/.claude/projects and ~/.gemini/antigravity/ and writes board.html + stats-data.js)
4. Open board.html in my browser and tell me the full path.
5. To keep it live, start `python claude-code-home-counter/counter.py --watch 60` in the background.
Everything runs locally; do not upload any of my data anywhere.
```

## Privacy

`counter.py` (and `counter-core`) only reads `~/.claude/projects` and `~/.gemini/antigravity/` on
your own computer (opening `conversation_summaries.db` strictly read-only) and writes local output
files. No network calls, no telemetry, nothing leaves the machine. The repo ships only code and a
demo page (`index.html` / `docs/demo.jpg`) with synthetic fake numbers — none of your data is in it.

## How it counts (so the numbers mean something)

- A **session** is one top-level Claude Code transcript file or one top-level Antigravity conversation; **messages** counts user/assistant/system/attachment turns (`USER_INPUT` / `PLANNER_RESPONSE` in Antigravity).
- **Tokens** sum input + output + cache-read (+ cache-write for Claude Code) across every turn with usage telemetry. Cache reads are usually the largest share — that is real context volume processed by the API.
- **API value** prices each turn once (de-duplicated by message id for Claude Code) using the public list prices in `counter.py` / `rust/src/main.rs`.
- **Cache saved** is the discount cache reads receive versus full input price.
- Subagent transcripts (`subagents/agent-*.jsonl` and nested Antigravity subagents) are included in tokens and cost without inflating top-level session counts.

Edit the `PRICE` table in `counter.py` / `rust/src/main.rs` or the `CUR` rates in `template.html` any time.

## License

MIT — see [LICENSE](LICENSE).
