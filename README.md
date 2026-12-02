[English](README.md) | [日本語](README.ja.md) | [简体中文](README.zh-CN.md) | [繁體中文](README.zh-TW.md) | [한국어](README.ko.md) | [Español](README.es.md) | [Français](README.fr.md) | [Deutsch](README.de.md) | [Português (Brasil)](README.pt-BR.md)

# Remnifold

A self-hosted Cloudflare memory server with remote MCP access and a standalone local app that recalls implementation history across project folders in Claude Code and Codex.

Completed work is saved in a shared collection with its project folder as provenance. Recall searches all memory spaces in one request, injects a concise index, and lets the assistant open a source record through MCP before reusing it.

## Requirements

- **Local app:** one native executable for Windows x64, macOS Apple Silicon or Linux x64/ARM64. No Node.js or plugin system is needed.
- **Server:** your own Cloudflare account with Workers, D1, Vectorize and Workers AI. Usage is billed to that account.

## Install the local app

Setup needs no GitHub account, keeps itself updated, and registers Claude Code and Codex when found.

- **Windows x64:** run the signed [`RemnifoldApp-win-Setup.exe`](https://remnifold-updates.kagayoi.com/velopack/RemnifoldApp-win-Setup.exe); no administrator rights are needed.
- **macOS Apple Silicon:** open the signed and notarized `RemnifoldApp-osx-Setup.pkg`.
- **Linux:** keep `RemnifoldApp-linux-<x64|arm64>.AppImage` in a permanent location, make it executable and run it once.

The strict `remnifold install` route is frozen at 1.0.32; run Setup for newer versions.

Connect to your server and enter the API key at the hidden prompt (`--force` updates an existing connection):

```sh
remnifold setup --base-url https://your-worker.example.workers.dev
```

Run the `whoAmI` MCP tool to verify. `remnifold import --limit 10` previews importing Codex sessions; add `--apply` to upload sanitized records.

## Create or update a server

Provide a Cloudflare API token through `CLOUDFLARE_API_TOKEN` or `--token-stdin` and preview with read-only discovery:

```sh
remnifold server-setup --account-id <account-id>
```

For an existing installation, pass `--config <existing-jsonc-path>` and check that the plan reuses your resources; never create a replacement server for an upgrade. Then supply the existing key through `REMNIFOLD_API_KEY` and apply:

```sh
remnifold server-setup --account-id <account-id> --apply --location apac
```

`--apply` creates missing resources, applies additive D1 migrations, deploys the Worker and verifies MCP access. Update the server before clients. Keep the resumable state file outside the repository and rerun the same command after a failure.

## Connect a remote MCP client

Use `https://your-worker.example.workers.dev/mcp` as the Streamable HTTP endpoint. Clients authenticate with OAuth 2.1 (dynamic registration, PKCE) by entering the memory API key on the authorization page, or send the key as a Bearer credential. Tool use is up to the model, so ask explicitly to search or save when needed.

## Memory behavior

- **Search:** `search_memory` searches across sessions; read results with `getDocument` and browse with `listTopics`, `listDocuments` or `listMemories`.
- **Automatic recall:** off by default. `recallScope: session` injects only this session's records; `recallScope: all` searches every session. The default is three records within 3,000 UTF-16 units.
- **Capture:** each completed turn is saved with safe retries. Common secrets are redacted, but do not rely on redaction for sensitive content.
- **Checkpoints:** projects are consolidated daily or with `consolidate_memory`. Originals are always kept.

## Memory organization

Use the [organize-memory skill](skills/organize-memory/SKILL.md), for example "organize the last 7 days of memory". It runs `remnifold memory-organize prepare|lookup|commit|sources` with the owner API key in bounded batches and never deletes originals.

## Upgrading from 1.x names

Remove any `kagayoi-memory`, `cloudflare-supermemory` or `remnifold` Codex plugin and install the app. Former configuration files and environment variables are still read; run `remnifold setup` to write `remnifold.json`.

## About

Remnifold implements its own API, independent of hosted Supermemory, and never touches Codex's built-in memory files. Architecture: [DESIGN.md](https://github.com/1llum1n4t1s/remnifold/blob/main/DESIGN.md). Contributing: [AGENTS.md](https://github.com/1llum1n4t1s/remnifold/blob/main/AGENTS.md).

Licensed under the [MIT License](LICENSE).
