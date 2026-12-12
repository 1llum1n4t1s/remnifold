[English](README.md) | [日本語](README.ja.md) | [简体中文](README.zh-CN.md) | [繁體中文](README.zh-TW.md) | [한국어](README.ko.md) | [Español](README.es.md) | [Français](README.fr.md) | [Deutsch](README.de.md) | [Português (Brasil)](README.pt-BR.md)

# Remnifold

自托管的 Cloudflare 记忆服务器，支持远程 MCP 访问，并配有独立的本地应用，可在 Claude Code 和 Codex 中跨项目文件夹回忆实现历史。

已完成的工作会保存到共享集合中，并以其项目文件夹作为出处。回忆会在一次请求中搜索所有记忆空间，注入简明的索引，并允许助手在复用之前通过 MCP 打开源记录。

## 要求

- **本地应用：** 适用于 Windows x64、macOS Apple Silicon 或 Linux x64/ARM64 的单个原生可执行文件。无需 Node.js 或插件系统。
- **服务器：** 您自己的 Cloudflare 账户，需启用 Workers、D1、Vectorize 和 Workers AI。费用由该账户承担。

## 安装本地应用

Setup 无需 GitHub 账户，会自动保持更新，并在发现 Claude Code 和 Codex 时为其注册。

- **Windows x64：** 运行已签名的 [`RemnifoldApp-win-Setup.exe`](https://remnifold-updates.kagayoi.com/velopack/RemnifoldApp-win-Setup.exe)，无需管理员权限。
- **macOS Apple Silicon：** 打开已签名并经过公证的 `RemnifoldApp-osx-Setup.pkg`。
- **Linux：** 将 `RemnifoldApp-linux-<x64|arm64>.AppImage` 放在固定位置，赋予可执行权限并运行一次。

严格的 `remnifold install` 路径已在 1.0.32 冻结；更新的版本请运行 Setup。

连接到您的服务器，并在隐藏提示处输入 API 密钥（`--force` 会更新现有连接）：

```sh
remnifold setup --base-url https://your-worker.example.workers.dev
```

运行 `whoAmI` MCP 工具进行验证。`remnifold import --limit 10` 预览导入 Codex 会话；添加 `--apply` 可上传已脱敏的记录。

## 创建或更新服务器

通过 `CLOUDFLARE_API_TOKEN` 或 `--token-stdin` 提供 Cloudflare API 令牌，并用只读探测进行预览：

```sh
remnifold server-setup --account-id <account-id>
```

对于现有安装，请传入 `--config <existing-jsonc-path>`，并确认计划复用了您的资源；升级时切勿创建替代服务器。然后通过 `REMNIFOLD_API_KEY` 提供现有密钥并应用：

```sh
remnifold server-setup --account-id <account-id> --apply --location apac
```

`--apply` 会创建缺失的资源，应用仅增量的 D1 迁移，部署 Worker 并验证 MCP 访问。请先更新服务器，再更新客户端。可恢复的状态文件请放在仓库之外，失败后重新运行同一命令。

## 连接远程 MCP 客户端

使用 `https://your-worker.example.workers.dev/mcp` 作为 Streamable HTTP 端点。客户端通过 OAuth 2.1（动态注册、PKCE）进行认证，在授权页面输入记忆 API 密钥，或将密钥作为 Bearer 凭据发送。是否使用工具由模型决定，因此需要时请明确要求搜索或保存。

## 记忆行为

- **搜索：** `search_memory` 跨会话搜索；用 `getDocument` 读取结果，用 `listTopics`、`listDocuments` 或 `listMemories` 浏览。
- **自动回忆：** 默认关闭。`recallScope: session` 仅注入当前会话的记录；`recallScope: all` 搜索所有会话。默认是在 3,000 个 UTF-16 单位内取三条记录。
- **捕获：** 每个完成的回合都会安全重试并保存。常见的密钥会被脱敏，但请勿依赖脱敏来保护敏感内容。
- **检查点：** 项目每天整合一次，或通过 `consolidate_memory` 整合。原始记录始终保留。

## 记忆整理

使用 [organize-memory 技能](skills/organize-memory/SKILL.md)，例如“整理最近 7 天的记忆”。它以所有者 API 密钥分批、限量地运行 `remnifold memory-organize prepare|lookup|commit|sources`，且绝不删除原始记录。

## 从 1.x 名称升级

移除所有 `kagayoi-memory`、`cloudflare-supermemory` 或 `remnifold` 的 Codex 插件，然后安装该应用。原有的配置文件和环境变量仍会被读取；运行 `remnifold setup` 以写入 `remnifold.json`。

## 关于

Remnifold 实现了自己的 API，独立于托管的 Supermemory，并且绝不触碰 Codex 内置的记忆文件。架构：[DESIGN.md](https://github.com/1llum1n4t1s/remnifold/blob/main/DESIGN.md)。贡献：[AGENTS.md](https://github.com/1llum1n4t1s/remnifold/blob/main/AGENTS.md)。

采用 [MIT License](LICENSE) 授权。
