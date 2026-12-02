# Engram

[日本語](README.ja.md)

**Engram** is a portable, single-binary SQLite hippocampal memory plugin for AI coding agents ([Agent Plugins v1.0.0](https://agent-plugins.org/specification) compliant).

It gives coding agents a **forget-by-default, TTL-first** cross-session memory layer—with hybrid FTS5 `trigram` + short-query search, pluggable semantic gatekeeping (zero-dependency local heuristics or TypeSafe/Jev), asynchronous sleep-batch log consolidation, cache-safe MCP recall, background scheduling, and a built-in local HTML viewer.

![Engram Local HTML Viewer](docs/viewer.png)

## Why Engram

- **Forget by default (TTL-first)**: Every stored memory starts with a finite TTL and automatically expires into a 30-day recoverable trash unless recalled (reinforced) or marked as a high-pain lesson.
- **Strict boundary between contracts and memory**: Engram stores enduring user style (`profile`), ongoing context (`episode`), and costly failure lessons (`pain`). It never silently edits `AGENTS.md` / `GEMINI.md` / `SKILL.md`; repeated hits and high-pain lessons are queued in `promotion_queue` for explicit human review.
- **Separation of powers**: The conversational LLM does not decide what to remember or forget. Deterministic Rust + SQLite manages decay clocks and audit trails, while a pluggable gatekeeper evaluates candidates asynchronously during sleep consolidation.
- **Prompt-cache safe**: No per-turn dynamic memory injection. Use `engram hook-brief` (or MCP `brain_brief`) once at session start and call MCP `brain_recall` only when deeper context is needed.
- **Zero plaintext secrets**: `PLUGIN_ROOT` stays immutable and public-safe; SQLite data lives in your OS app data directory by default (override via `ENGRAM_DATA_DIR` or `--data-dir`), shared cleanly across MCP, hooks, CLI, viewer, and scheduled sleep. Secret-like tokens and private key blocks are automatically redacted to `[REDACTED]` before storage or external judge calls.

## Requirements

- **Rust toolchain** (`cargo` and `rustc`; verified with `rustc 1.99.1` / `cargo 1.99.1`). SQLite 3 with FTS5 (`trigram` tokenizer) is bundled statically via `rusqlite`.
- **Optional (L1 semantic gatekeeper)**: [TypeSafe / Jev](https://docs.typesafe.ai/) via `typesafe-keychain` (reads credentials from OS Keychain; Engram falls back cleanly to L0 zero-dependency local mode when absent).
- **OS**: macOS (full support including `launchd` background scheduler) and Linux (CLI / MCP / HTML viewer supported; use `systemd` user timer or `cron` for periodic `engram sleep`).

Check your Rust toolchain:

```bash
rustc --version
cargo --version
```

## Build & Install

```bash
git clone https://github.com/mlabo-org/engram.git
cd engram
./scripts/build.sh
```

This builds a single self-contained release binary at `./bin/engram` and cleans up its temporary Cargo target directory automatically.

On macOS, you can optionally sign the binary with your local certificate via an environment variable (never hardcoded in source):

```bash
ENGRAM_SIGN_IDENTITY="Your Code Signing Identity" ./scripts/build.sh
```

### Registering with Agent Hosts

- **Agent Plugins v1.0.0 compliant hosts**: Point the host at the repository root containing `plugin.json`, `mcp.json`, and `skills/engram/SKILL.md`.
- **Antigravity**: Symlink the repository to `~/.gemini/config/plugins/engram`. Optionally add `engram hook-brief` to `~/.gemini/config/hooks.json` under `SessionStart`.
- **Claude Code / Codex**: Compatible `.claude-plugin/plugin.json` and `.codex-plugin/plugin.json` manifests are included alongside the portable root manifests.

## Quick Start

```bash
# 1. Verify database path, judge backend, and discovered host log directories
./bin/engram doctor

# 2. Preview sleep consolidation without writing to SQLite
./bin/engram sleep --dry-run --max-sessions 5

# 3. Run incremental sleep consolidation (ingest logs -> judge -> TTL sweep)
./bin/engram sleep

# 4. Recall memories (3-stage FTS5 trigram AND -> OR -> LIKE + optional Jev filter)
./bin/engram recall "SQLite"

# 5. Explicitly remember or forget an item
./bin/engram remember --title "Build rule" --summary "Always run tests before tagging" --layer pain
./bin/engram status

# 6. Open the local HTML viewer on 127.0.0.1:17420 (safely replaces any existing viewer, detaches, and opens)
./bin/engram ui --detach --open
```

### Hands-Free Background Operation (macOS)

Install the background `launchd` LaunchAgent (`dev.engram.sleep`) to run incremental sleep consolidation every hour with low priority (`Background`, `Nice 10`):

```bash
./bin/engram schedule install --interval-secs 3600 --max-sessions 20
./bin/engram schedule status
./bin/engram schedule uninstall
```

### SessionStart Auto-Brief Hook (Optional)

Register `./bin/engram hook-brief` as a `SessionStart` hook to inject a compact (<= 900 chars), cache-safe memory brief once when a new session begins. It infers `project:<name>` scope from stdin `cwd` when present and is strictly fail-open (prints `{}` and exits `0` when empty or on error).

## Architecture & Configuration

Persistent state is stored outside the repository under `--data-dir`, `ENGRAM_DATA_DIR`, or the OS standard app data directory (macOS: `~/Library/Application Support/engram/`, Linux: `$XDG_DATA_HOME/engram/`):

- `brain.sqlite`: WAL-mode SQLite database with 6 tables (`memories`, `memories_fts` FTS5 `trigram`, `memory_events`, `consolidation_runs`, `promotion_queue`, `schema_migrations`).
- `config.json`: Auto-generated on first run:
  - `judge_mode`: `"auto"` (uses `typesafe-keychain` if available, else `"local"`), `"jev"`, or `"local"`
  - `thresholds`: `save_min` (`0.68`), `strong_min` (`0.90`), `pain_min` (`0.75`), `pain_layer_min` (`0.68`), `promotion_pain_min` (`0.80`), `promotion_prob_min` (`0.90`), `recall_min` (`0.55`), `promote_access_count` (`3`)
  - `ttl`: tentative episode (`14d`), strong episode (`60d`), profile (`90d`), pain (`180d`), recall bonus (`+14d`, cap `180d`)
  - `ingest`: Antigravity `transcript.jsonl` enabled by default; Claude Code (`claude_enabled`) and Codex (`codex_enabled`) directories are opt-in; optional `scope_rules` for custom keyword-to-scope mapping.

## Known Limitations & Privacy Notes

- **Local-first storage**: All memories, checkpoints, and audit events stay in your local `brain.sqlite`. The built-in HTML viewer binds strictly to `127.0.0.1` and requires an `X-Engram-Client: ui` header on mutating `POST` requests.
- **External calls when Jev is enabled**: If `typesafe-keychain` is present and `judge_mode` is `"auto"` or `"jev"`, sanitized turn excerpts (with transport tags stripped and secret patterns redacted) are sent to the TypeSafe API via `typesafe-keychain`. Set `"judge_mode": "local"` in `config.json` for 100% offline operation.
- **Viewer UI locale & theme**: The viewer supports instant **Japanese / English (`日本語` / `EN`)** switching and **Auto / Light / Dark** theme switching (persisted in `localStorage`), and stored memories/search (FTS5 `trigram` + short-query `LIKE` fallback) fully support both English and Japanese (CJK) text.
- **Scheduler OS support**: `engram schedule` manages macOS `launchd` agents. Linux users should schedule `engram sleep` via `systemd` user timers or `cron`.
- **No built-in LLM summarizer yet**: v0.1 focuses on deterministic SQLite storage, TTL lifecycle, and L0/L1 gatekeeping; summaries are extracted directly from cleaned turn text without invoking an extra generative LLM.

## Testing

```bash
cargo test
```

## License

MIT — see [LICENSE](LICENSE).
