# Engram（エングラム）

[English](README.md)

**Engram** は、AI コーディングエージェント向けのポータブルな単一バイナリ SQLite 海馬メモリプラグインです（[Agent Plugins v1.0.0](https://agent-plugins.org/specification) 準拠）。

「デフォルトは忘却（TTL ファースト）」を軸に、日本語対応のハイブリッド全文検索（SQLite FTS5 `trigram`＋短語 `LIKE` 補助）、プラガブルな海馬検問（ゼロ依存ローカル／TypeSafe Jev）、非同期の睡眠バッチログ吸い上げ、プロンプトキャッシュ非破壊の MCP 想起、バックグラウンド定期実行、ローカル HTML ビューアを Rust 単一バイナリにまとめています。

![Engram ローカル HTML ビューア](docs/viewer.png)

## 設計の 5 原則

- **デフォルトは忘却（TTL ファースト）**：すべての記憶は有限の TTL を持って生まれ、使われなければ 30 日復元可能なゴミ箱（`forgotten`）へ自動で落ちます。想起されるたびに TTL が自動延長されます。
- **契約と記憶の厳格分離**：扱うのはユーザー像（`profile`）・進行中文脈（`episode`）・強い訂正や致命的な教訓（`pain`）のみ。`AGENTS.md` / `GEMINI.md` / `SKILL.md` を裏から書き換えず、昇格候補は `promotion_queue` で人間の承認を待ちます。
- **三役分担（迎合・自己防衛の隔離）**：会話当事者の LLM に採否を決めさせず、忘却時計＝Rust＋SQLite、海馬検問＝第三者審判（Jev またはローカル）、ログ吸い上げ＆整理＝非同期睡眠バッチ（`engram sleep`）に分離しています。
- **プロンプトキャッシュ非破壊**：毎ターンの動的メモリ注入を行いません。セッション起動時 1 回の極薄ブリーフ（`engram hook-brief` / MCP `brain_brief`）と、必要なときだけ呼ぶオンデマンド MCP `brain_recall` の二段構えです。
- **ゼロ秘密・データ完全分離**：リポジトリ（`PLUGIN_ROOT`）は不変かつ公開可能に保ち、SQLite DB はデフォルトで OS 標準アプリデータ領域へ分離します（`ENGRAM_DATA_DIR` または `--data-dir` で上書き可）。MCP・フック・CLI・ビューア・定期睡眠のすべてが同じ DB を共有します。API キーや秘密鍵パターンは保存・外部審判送信前に自動で `[REDACTED]` へマスクされます。

## 動作要件

- **Rust ツールチェーン**（`cargo` / `rustc`、`rustc 1.99.1` / `cargo 1.99.1` で検証済み）。SQLite 3（FTS5 `trigram` 有効）は `rusqlite` に静的同梱されるため外部 DB 不要です。
- **任意（L1 意味検問）**：[TypeSafe / Jev](https://docs.typesafe.ai/) の `typesafe-keychain`（OS Keychain 経由で認証。未導入環境ではゼロ依存の L0 ローカルモードへ自動縮退します）。
- **OS**：macOS（`launchd` 自動スケジュール含めフル対応）、Linux（CLI / MCP / HTML ビューア対応、定期睡眠は `systemd` user timer または `cron` を利用）。

ツールチェーン確認コマンド：

```bash
rustc --version
cargo --version
```

## ビルドと導入

```bash
git clone https://github.com/mlabo-org/engram.git
cd engram
./scripts/build.sh
```

単一リリースバイナリ `./bin/engram` を生成し、一時 Cargo ビルドディレクトリを自動削除します。

macOS でローカル開発証明書による署名を行う場合は、ソースに証明書名を書き込まず環境変数で渡します：

```bash
ENGRAM_SIGN_IDENTITY="Your Code Signing Identity" ./scripts/build.sh
```

### 各エージェントホストへの登録

- **Agent Plugins v1.0.0 対応ホスト**：`plugin.json` / `mcp.json` / `skills/engram/SKILL.md` を含むリポジトリルートを登録します。
- **Antigravity**：リポジトリを `~/.gemini/config/plugins/engram` へシンボリックリンクします。起動時自動ブリーフを使う場合は `~/.gemini/config/hooks.json` の `SessionStart` に `engram hook-brief` を追加します。
- **Claude Code / Codex**：ポータブルマニフェストに加えて互換用の `.claude-plugin/plugin.json` と `.codex-plugin/plugin.json` を同梱しています。

## クイックスタート

```bash
# 1. DB パス・審判バックエンド・検出されたログディレクトリの診断
./bin/engram doctor

# 2. 会話ログ吸い上げ＆海馬検問のドライラン（SQLite へ書き込まない）
./bin/engram sleep --dry-run --max-sessions 5

# 3. 睡眠バッチの本番実行（増分吸い上げ → 検問 → TTL 減衰・ゴミ箱掃除）
./bin/engram sleep

# 4. 記憶の想起（FTS5 trigram AND → OR → LIKE の 3 段検索＋任意 Jev フィルタ）
./bin/engram recall "海馬"

# 5. 明示的な記録・状態確認
./bin/engram remember --title "設計方針" --summary "反復作業だけを構造化する" --layer profile
./bin/engram status

# 6. ローカル HTML ビューアを 127.0.0.1:17420 で起動（既存のビューアがあれば安全に停止→1 台だけデタッチ起動して開く）
./bin/engram ui --detach --open
```

### 完全放置のバックグラウンド自動睡眠（macOS）

macOS の `launchd` エージェント（`dev.engram.sleep`）を登録すると、裏で 1 時間おきに低優先度（`Background`, `Nice 10`）で増分睡眠バッチが自動実行されます：

```bash
./bin/engram schedule install --interval-secs 3600 --max-sessions 20
./bin/engram schedule status
./bin/engram schedule uninstall
```

### SessionStart 自動ブリーフ連携（任意）

`SessionStart` フックに `./bin/engram hook-brief` を登録すると、新規セッション起動時に 1 回だけ極薄ブリーフ（最大 900 文字・キャッシュ非破壊）が自動注入されます。stdin の `cwd` から `project:<name>` スコープを自動推定し、DB が空またはエラー時は `{}` を返して終了コード `0` で安全に素通りします。

## データ構造と設定

永続データはリポジトリ外（`--data-dir`、`ENGRAM_DATA_DIR`、または OS 標準データ領域：macOS は `~/Library/Application Support/engram/`、Linux は `$XDG_DATA_HOME/engram/`）に保存されます。

- `brain.sqlite`：WAL モードの SQLite 6 テーブル構成（`memories`、`memories_fts` FTS5 `trigram`、`memory_events`、`consolidation_runs`、`promotion_queue`、`schema_migrations`）。
- `config.json`（初回自動生成）：
  - `judge_mode`：`"auto"`（`typesafe-keychain` があれば Jev、無ければ `"local"`）、`"jev"`、`"local"`
  - `thresholds`：`save_min`（`0.68`）、`strong_min`（`0.90`）、`pain_min`（`0.75`）、`pain_layer_min`（`0.68`）、`promotion_pain_min`（`0.80`）、`promotion_prob_min`（`0.90`）、`recall_min`（`0.55`）、`promote_access_count`（`3`）
  - `ttl`：仮置きエピソード（14 日）、強いエピソード（60 日）、プロファイル（90 日）、痛み枠（180 日）、想起ボーナス（+14 日・上限 180 日）
  - `ingest`：Antigravity `transcript.jsonl` は既定有効、Claude Code / Codex はオプトイン、任意の `scope_rules`（キーワード→スコープ対応）を設定可能。

## 既知の制限とプライバシーに関する注記

- **ローカル完結ストレージ**：記憶・チェックポイント・監査ログはすべてローカルの `brain.sqlite` に保存されます。HTML ビューアは `127.0.0.1` のみにバインドし、更新系 `POST` には `X-Engram-Client: ui` ヘッダを要求します。
- **Jev 有効時の外部通信**：`typesafe-keychain` が利用可能かつ `judge_mode` が `"auto"` または `"jev"` の場合、輸送タグ除去・シークレット自動マスク済みの抜粋が `typesafe-keychain` 経由で TypeSafe API へ送信されます。完全オフラインで運用する場合は `config.json` で `"judge_mode": "local"` を指定してください。
- **ビューア UI の言語・テーマ**：画面右上のトグルから **日本語 / English** 切り替えと **自動 / ライト / ダーク** の明るさ切り替えに対応しています（`localStorage` 保存）。全文検索（FTS5 `trigram`＋短語 `LIKE` 補助）も日英両対応です。
- **自動スケジューラの OS 対応**：`engram schedule` は macOS の `launchd` 専用です。Linux では `systemd` user timer または `cron` から `engram sleep` を実行してください。
- **LLM 要約圧縮は未搭載（v0.1）**：v0.1 は SQLite 管理・TTL ライフサイクル・L0/L1 検問に特化しており、追加の生成 LLM による文章要約は行わず整形済みの発話抜粋を保持します。

## テスト

```bash
cargo test
```

## ライセンス

MIT — [LICENSE](LICENSE) を参照してください。
