[English](README.md) | [日本語](README.ja.md) | [简体中文](README.zh-CN.md) | [繁體中文](README.zh-TW.md) | [한국어](README.ko.md) | [Español](README.es.md) | [Français](README.fr.md) | [Deutsch](README.de.md) | [Português (Brasil)](README.pt-BR.md)

# Remnifold

自行代管的 Cloudflare 記憶伺服器，支援遠端 MCP 存取，並附有獨立的本機應用程式，可在 Claude Code 與 Codex 中跨專案資料夾回想實作歷程。

已完成的工作會儲存到共用集合中，並以其專案資料夾作為出處。回想會在一次請求中搜尋所有記憶空間，注入簡潔的索引，並讓助理在重複使用之前透過 MCP 開啟來源紀錄。

## 需求

- **本機應用程式：** 適用於 Windows x64、macOS Apple Silicon 或 Linux x64/ARM64 的單一原生可執行檔。不需要 Node.js 或外掛系統。
- **伺服器：** 您自己的 Cloudflare 帳戶，需啟用 Workers、D1、Vectorize 與 Workers AI。費用由該帳戶負擔。

## 安裝本機應用程式

Setup 不需要 GitHub 帳戶，會自動保持更新，並在找到 Claude Code 與 Codex 時為其註冊。

- **Windows x64：** 執行已簽署的 [`RemnifoldApp-win-Setup.exe`](https://remnifold-updates.kagayoi.com/velopack/RemnifoldApp-win-Setup.exe)，不需要系統管理員權限。
- **macOS Apple Silicon：** 開啟已簽署並經過公證的 `RemnifoldApp-osx-Setup.pkg`。
- **Linux：** 將 `RemnifoldApp-linux-<x64|arm64>.AppImage` 放在固定位置，設為可執行並執行一次。

嚴格的 `remnifold install` 路徑已在 1.0.32 凍結；較新的版本請執行 Setup。

連線到您的伺服器，並在隱藏提示處輸入 API 金鑰（`--force` 會更新現有連線）：

```sh
remnifold setup --base-url https://your-worker.example.workers.dev
```

執行 `whoAmI` MCP 工具進行驗證。`remnifold import --limit 10` 預覽匯入 Codex 工作階段；加上 `--apply` 可上傳已去識別的紀錄。

## 建立或更新伺服器

透過 `CLOUDFLARE_API_TOKEN` 或 `--token-stdin` 提供 Cloudflare API 權杖，並以唯讀探索進行預覽：

```sh
remnifold server-setup --account-id <account-id>
```

對於既有的安裝，請傳入 `--config <existing-jsonc-path>`，並確認計畫重複使用了您的資源；升級時切勿建立替代伺服器。接著透過 `REMNIFOLD_API_KEY` 提供既有的金鑰並套用：

```sh
remnifold server-setup --account-id <account-id> --apply --location apac
```

`--apply` 會建立缺少的資源，套用僅新增的 D1 遷移，部署 Worker 並驗證 MCP 存取。請先更新伺服器，再更新用戶端。可續行的狀態檔請放在儲存庫之外，失敗後重新執行同一個命令。

## 連接遠端 MCP 用戶端

使用 `https://your-worker.example.workers.dev/mcp` 作為 Streamable HTTP 端點。用戶端透過 OAuth 2.1（動態註冊、PKCE）進行驗證，在授權頁面輸入記憶 API 金鑰，或將金鑰作為 Bearer 憑證傳送。是否使用工具由模型決定，因此需要時請明確要求搜尋或儲存。

## 記憶行為

- **搜尋：** `search_memory` 跨工作階段搜尋；以 `getDocument` 讀取結果，並以 `listTopics`、`listDocuments` 或 `listMemories` 瀏覽。
- **自動回想：** 預設關閉。`recallScope: session` 僅注入目前工作階段的紀錄；`recallScope: all` 搜尋所有工作階段。預設是在 3,000 個 UTF-16 單位內取三筆紀錄。
- **擷取：** 每個完成的回合都會安全重試並儲存。常見的機密會被遮蔽，但請勿依賴遮蔽來保護敏感內容。
- **檢查點：** 專案每天整合一次，或透過 `consolidate_memory` 整合。原始紀錄一律保留。

## 記憶整理

使用 [organize-memory 技能](skills/organize-memory/SKILL.md)，例如「整理最近 7 天的記憶」。它以擁有者 API 金鑰分批、限量地執行 `remnifold memory-organize prepare|lookup|commit|sources`，且絕不刪除原始紀錄。

## 從 1.x 名稱升級

移除所有 `kagayoi-memory`、`cloudflare-supermemory` 或 `remnifold` 的 Codex 外掛，然後安裝該應用程式。原有的設定檔與環境變數仍會被讀取；執行 `remnifold setup` 以寫入 `remnifold.json`。

## 關於

Remnifold 實作了自己的 API，獨立於代管的 Supermemory，且絕不碰觸 Codex 內建的記憶檔案。架構：[DESIGN.md](https://github.com/1llum1n4t1s/remnifold/blob/main/DESIGN.md)。貢獻：[AGENTS.md](https://github.com/1llum1n4t1s/remnifold/blob/main/AGENTS.md)。

採用 [MIT License](LICENSE) 授權。
