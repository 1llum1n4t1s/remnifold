---
name: run-remnifold
description: Remnifold（Cloudflare の記憶サーバーと MCP クライアント）をビルド・起動・実行し、ローカルの記憶サーバーで保存と検索の動作確認、テストを行う。
---

`driver.mjs` が実物の Worker を workerd でローカル起動し、debug 版の `remnifold mcp` で保存・検索・全文取得まで通す。
D1 は Durable Object の SQLite、AI と Vectorize は固定応答の代用。Cloudflare には接続しない。画面は無い。
前提は Windows x64、Rust、Bun。

## 起動して操作（まずこれ）

```powershell
cargo build --locked -p remnifold
bun --no-env-file .claude/skills/run-remnifold/driver.mjs
```

最後に `OK` が出れば成功。終了時に自分の PID だけ止めて作業データ（`%TEMP%\run-remnifold\work-*`）を消す。

## CLI

```powershell
.\target\debug\remnifold.exe --help
```

## テスト

```powershell
cargo test --locked -p remnifold --lib paths::
```

サーバー契約テストと全体の確認は `docs/agents/validation.md`（`cargo xtask ...`）。

## 落とし穴

- `setup`・`install`・`connect`・`server-setup` は実環境や Cloudflare を変える。検証では実行しない（`AGENTS.md`）。
- 手で起動するときは `REMNIFOLD_HOME` を必ず隔離し、継承した `REMNIFOLD_*` を外す。
- driver は `.devtools` の固定版 workerd・esbuild（版は `dev/toolchain.json`）を使う。無ければ `cargo xtask prepare`。
