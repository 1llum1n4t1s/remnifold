# Release process

Setup のパッケージングは `scripts/velopack/` の PowerShell/Bash と外部の `vpk`、Windows 署名の Sigilune を使い、Node.js は使わない。本番は packId `RemnifoldApp` で `pack-windows.ps1 -Sign`、`pack-macos.sh --sign`、`pack-linux.sh` を実行する。`release-velopack.yml` が `publish-r2.ps1` で不変の版付きオブジェクトを書き、`releases.<channel>.json` を最後に書く。

公開は `main` のコミット上の軽量タグ `v<x.y.z>` の push で始まり、GitHub Releases は作らない。`gh workflow run release-velopack.yml --ref v<x.y.z>` で再実行できる。

1. シークレットなしの `gate` が `scripts/velopack/wait-main-ci.sh` を実行する。タグは既定ブランチの祖先上の `v<.codex-plugin/plugin.json version>` と完全一致し、そのコミットの既定ブランチの `ci.yml` push が成功しなければならない。待機後にタグを再確認する。
2. `r2-release` で 4 つの独立ジョブを動かす。Windows は Certum/Sigilune、macOS は一時キーチェーンの Developer ID と公証、Linux x64/ARM64 は glibc 2.39 以下を要求する。Sigilune は移動タグ `v1`（配信に成功した最新版を指す）から git で取得し、版はその `Cargo.toml` から決める。vpk は NuGet の最新安定版を使うので、`velopack` クレートが古いと梱包で止まる（[Setup installer](setup-installer-velopack.md) を参照）。
3. 各ジョブは `cargo xtask ci-release-tag` の後、公開済みチャンネルを飛ばし、より新しい版が載っていれば失敗する。

配信に成功した `publish-r2.ps1` は、最後に `prune-r2.ps1` で `velopack/` の旧版を清掃する（R2 の無料枠に収めるため）。残すのは、版番号を含まない固定名、全チャンネルの `releases.*.json`・`assets.*.json`・`RELEASES*` が参照するファイル、一覧にある新しい 2 世代（現行版と直前の 1 版）、凍結した strict 経路の bootstrap（版 1.0.32 以下）。直近 24 時間以内に書かれた（または更新時刻が不明な）オブジェクトも消さない（チャンネルごとの配信は別の版と並行しうるため、nupkg を置いてから manifest を置くまでの途中状態を守る）。今回の版が新しい 2 世代に入らない場合（古い版の配信など）も何も消さず警告で止まる。manifest の取得・形式の検査や参照先の確認に失敗したら何も消さず、清掃の失敗は警告にとどめる（`-AllowOlderVersion` の配信では行わない）。`releases/` と `velopack/` の外には触れない。`pwsh scripts/velopack/prune-r2.ps1 -DryRun` で削除計画だけを確認できる。

Windows は署名済み `lib/app/remnifold.exe` をブートストラップとして取り出し、Authenticode の状態、署名者 CN、タイムスタンプを検証する。`publish-r2.ps1` は公開最大版より低い版を拒む（意図したロールバックだけ `-AllowOlderVersion`）。署名を `ci.yml` に移さない。

`publish-r2.ps1` は一時的な失敗（通信失敗、結果不明の送信、5xx・408・429、送信後の照合の読み取り失敗）を 1 オブジェクトあたり最大 4 回まで試します。版付きの nupkg を R2 へ置いた後、再試行しても失敗が残った場合は、再ビルドでバイト列が変わるため同じ版では再開できません。patch を上げて出し直します。

スクリプトの手動公開は外部への書き込みなので明示的な依頼が必要。R2 の信頼境界は [r2-publication-and-trust.md](r2-publication-and-trust.md) を読む。

ジョブ名は `windows-installer`、`macos-installer`、`linux-installer`。スクリプトは全て `scripts/velopack/`、ワークフローは `.github/workflows/release-velopack.yml`。
