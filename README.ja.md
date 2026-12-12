[English](README.md) | [日本語](README.ja.md) | [简体中文](README.zh-CN.md) | [繁體中文](README.zh-TW.md) | [한국어](README.ko.md) | [Español](README.es.md) | [Français](README.fr.md) | [Deutsch](README.de.md) | [Português (Brasil)](README.pt-BR.md)

# Remnifold

リモート MCP アクセスを備えたセルフホスト型の Cloudflare メモリサーバーと、Claude Code と Codex でプロジェクトフォルダーをまたいで実装履歴を呼び出すスタンドアロンのローカルアプリです。

完了した作業は、プロジェクトフォルダーを出所情報として共有コレクションに保存されます。リコールは 1 回のリクエストですべてのメモリスペースを検索し、簡潔なインデックスを注入します。アシスタントは、再利用する前に MCP 経由でソースレコードを開けます。

## 要件

- **ローカルアプリ:** Windows x64、macOS Apple Silicon、Linux x64/ARM64 向けの単一のネイティブ実行ファイルです。Node.js もプラグイン機構も不要です。
- **サーバー:** Workers、D1、Vectorize、Workers AI を使える、ご自身の Cloudflare アカウントが必要です。利用料金はそのアカウントに請求されます。

## ローカルアプリをインストールする

Setup は GitHub アカウントが不要で、自動的に最新の状態を保ち、見つかった Claude Code と Codex に登録します。

- **Windows x64:** 署名付きの [`RemnifoldApp-win-Setup.exe`](https://remnifold-updates.kagayoi.com/velopack/RemnifoldApp-win-Setup.exe) を実行します。管理者権限は不要です。
- **macOS Apple Silicon:** 署名・公証済みの `RemnifoldApp-osx-Setup.pkg` を開きます。
- **Linux:** `RemnifoldApp-linux-<x64|arm64>.AppImage` を恒久的な場所に置き、実行権限を付けて一度実行します。

厳格な `remnifold install` 経路は 1.0.32 で凍結されています。新しい版では Setup を実行してください。

サーバーに接続し、非表示のプロンプトで API キーを入力します（`--force` で既存の接続を更新します）。

```sh
remnifold setup --base-url https://your-worker.example.workers.dev
```

確認には `whoAmI` MCP ツールを実行します。`remnifold import --limit 10` は Codex セッションのインポートをプレビューし、`--apply` を付けるとサニタイズ済みのレコードをアップロードします。

## サーバーを作成または更新する

Cloudflare API トークンを `CLOUDFLARE_API_TOKEN` または `--token-stdin` で渡し、読み取り専用の探索でプレビューします。

```sh
remnifold server-setup --account-id <account-id>
```

既存のインストールでは `--config <existing-jsonc-path>` を渡し、計画が既存のリソースを再利用することを確認してください。アップグレードのために代わりのサーバーを作成してはいけません。そのうえで既存のキーを `REMNIFOLD_API_KEY` で渡して適用します。

```sh
remnifold server-setup --account-id <account-id> --apply --location apac
```

`--apply` は不足しているリソースを作成し、追加のみの D1 マイグレーションを適用し、Worker をデプロイして MCP アクセスを検証します。クライアントより先にサーバーを更新してください。再開用の状態ファイルはリポジトリの外に置き、失敗した場合は同じコマンドを再実行します。

## リモート MCP クライアントを接続する

`https://your-worker.example.workers.dev/mcp` を Streamable HTTP のエンドポイントとして使います。クライアントは OAuth 2.1（動的登録、PKCE）で認証し、認可ページでメモリ API キーを入力するか、キーを Bearer 認証情報として送ります。ツールを使うかどうかはモデル次第なので、必要なときは検索または保存を明示的に依頼してください。

## メモリの動作

- **検索:** `search_memory` はセッションをまたいで検索します。結果は `getDocument` で読み、`listTopics`、`listDocuments`、`listMemories` で閲覧します。
- **自動リコール:** 既定ではオフです。`recallScope: session` はこのセッションのレコードだけを注入し、`recallScope: all` はすべてのセッションを検索します。既定は 3,000 UTF-16 単位以内の 3 件です。
- **キャプチャ:** 完了した各ターンが、安全なリトライ付きで保存されます。一般的なシークレットは伏せられますが、機密性の高い内容では伏せ字に頼らないでください。
- **チェックポイント:** プロジェクトは毎日、または `consolidate_memory` で統合されます。原本は常に保持されます。

## メモリの整理

[organize-memory スキル](skills/organize-memory/SKILL.md)を使います（例:「直近 7 日間のメモリを整理して」）。オーナー API キーで `remnifold memory-organize prepare|lookup|commit|sources` を制限付きのバッチで実行し、原本は削除しません。

## 1.x の名前からのアップグレード

`kagayoi-memory`、`cloudflare-supermemory`、`remnifold` の Codex プラグインを削除し、アプリをインストールします。以前の設定ファイルと環境変数は引き続き読み込まれます。`remnifold setup` を実行すると `remnifold.json` が書き込まれます。

## このプロジェクトについて

Remnifold はホスト型 Supermemory とは独立した独自の API を実装し、Codex 組み込みのメモリファイルには一切触れません。アーキテクチャ: [DESIGN.md](https://github.com/1llum1n4t1s/remnifold/blob/main/DESIGN.md)。コントリビュート: [AGENTS.md](https://github.com/1llum1n4t1s/remnifold/blob/main/AGENTS.md)。

ライセンスは [MIT License](LICENSE) です。
