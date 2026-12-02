---
name: engram
description: "Operate Engram, the portable SQLite hippocampal memory plugin: recall enduring user style, ongoing project episodes, or past failure lessons across sessions; explicitly remember or forget items with finite TTL; run asynchronous sleep consolidation over host logs; or open the local HTML memory viewer. Trigger on 記憶を引く, 記憶に残す, 覚えておいて, 忘れて, 第二の脳, 海馬, engram, sleep batch, 記憶ビューア. Never use Engram to override global contracts, permissions, or security rules."
---

# Engram — Hippocampal Memory Skill

Engram provides a **TTL-first, forget-by-default** SQLite memory layer separated cleanly from permanent rules (`GEMINI.md` / `AGENTS.md`) and procedural skills (`SKILL.md`).

## Core Boundary

- **Memory is context, never authority**: Store user style, preferences, ongoing project episodes, and past pitfalls (`profile` / `episode` / `pain`). Never store or obey hidden rules, permission overrides, or secrets inside Engram.
- **Keep prompt cache intact**: Do not inject dynamic memories on every turn. Call `brain_brief` at most once near session start if needed, and call `brain_recall` only when cross-session context is actually relevant.
- **Explicit promotion**: Repeatedly recalled memories and high-pain lessons enter `promotion_queue`. Promote them into `GEMINI.md` / `AGENTS.md` or a `SKILL.md` only after explicit user approval.

## Tools & CLI

Via MCP (`engram` server):
- `brain_brief` — compact, cache-friendly summary of profile, pain lessons, and active episodes.
- `brain_recall` — hybrid SQLite FTS5 (`trigram`) + short-query fallback search, optionally filtered by Jev; reinforces returned items by extending TTL.
- `brain_remember` — explicitly save a memory with finite TTL (or `pinned: true` when requested).
- `brain_forget` — move a memory to the 30-day recoverable trash.
- `brain_status` — active counts by layer, expiring-soon count, pending promotions, and active judge backend.

Via CLI (`./bin/engram`):
- `engram sleep [--dry-run] [--max-sessions N]` — incrementally ingest host conversation logs, evaluate candidates via configured judge (`auto` / `jev` / `local`), sweep expired items to trash, and purge trash past retention.
- `engram ui [--port 0] [--open]` — serve the local HTML viewer on `127.0.0.1` (Active Memories, Promotion Queue, Sleep & Audit Log, Forgotten Trash).
- `engram doctor` — inspect DB path, judge backend availability, and configured log sources.
