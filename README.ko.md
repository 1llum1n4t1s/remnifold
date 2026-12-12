[English](README.md) | [日本語](README.ja.md) | [简体中文](README.zh-CN.md) | [繁體中文](README.zh-TW.md) | [한국어](README.ko.md) | [Español](README.es.md) | [Français](README.fr.md) | [Deutsch](README.de.md) | [Português (Brasil)](README.pt-BR.md)

# Remnifold

원격 MCP 접근을 지원하는 자체 호스팅 Cloudflare 메모리 서버와, Claude Code 및 Codex에서 프로젝트 폴더를 가로질러 구현 이력을 불러오는 독립 실행형 로컬 앱입니다.

완료된 작업은 프로젝트 폴더를 출처로 하여 공유 컬렉션에 저장됩니다. 리콜은 한 번의 요청으로 모든 메모리 공간을 검색하고 간결한 인덱스를 주입하며, 어시스턴트는 재사용하기 전에 MCP로 원본 레코드를 열 수 있습니다.

## 요구 사항

- **로컬 앱:** Windows x64, macOS Apple Silicon 또는 Linux x64/ARM64용 단일 네이티브 실행 파일입니다. Node.js나 플러그인 시스템이 필요하지 않습니다.
- **서버:** Workers, D1, Vectorize, Workers AI를 사용할 수 있는 본인의 Cloudflare 계정이 필요합니다. 사용료는 해당 계정에 청구됩니다.

## 로컬 앱 설치

Setup은 GitHub 계정이 필요 없고, 스스로 최신 상태를 유지하며, 발견된 Claude Code와 Codex를 등록합니다.

- **Windows x64:** 서명된 [`RemnifoldApp-win-Setup.exe`](https://remnifold-updates.kagayoi.com/velopack/RemnifoldApp-win-Setup.exe)를 실행합니다. 관리자 권한은 필요하지 않습니다.
- **macOS Apple Silicon:** 서명 및 공증된 `RemnifoldApp-osx-Setup.pkg`를 엽니다.
- **Linux:** `RemnifoldApp-linux-<x64|arm64>.AppImage`를 영구적인 위치에 두고, 실행 권한을 부여한 뒤 한 번 실행합니다.

엄격한 `remnifold install` 경로는 1.0.32에서 동결되었습니다. 더 새로운 버전은 Setup을 실행하세요.

서버에 연결하고 숨겨진 프롬프트에 API 키를 입력합니다(`--force`는 기존 연결을 갱신합니다).

```sh
remnifold setup --base-url https://your-worker.example.workers.dev
```

`whoAmI` MCP 도구를 실행해 확인합니다. `remnifold import --limit 10`은 Codex 세션 가져오기를 미리 보여 주며, `--apply`를 추가하면 정제된 레코드를 업로드합니다.

## 서버 만들기 또는 업데이트

`CLOUDFLARE_API_TOKEN` 또는 `--token-stdin`으로 Cloudflare API 토큰을 제공하고, 읽기 전용 탐색으로 미리 봅니다.

```sh
remnifold server-setup --account-id <account-id>
```

기존 설치에서는 `--config <existing-jsonc-path>`를 전달하고, 계획이 기존 리소스를 재사용하는지 확인하세요. 업그레이드를 위해 대체 서버를 만들어서는 안 됩니다. 그런 다음 기존 키를 `REMNIFOLD_API_KEY`로 제공하고 적용합니다.

```sh
remnifold server-setup --account-id <account-id> --apply --location apac
```

`--apply`는 누락된 리소스를 만들고, 추가 전용 D1 마이그레이션을 적용하고, Worker를 배포하고, MCP 접근을 검증합니다. 클라이언트보다 서버를 먼저 업데이트하세요. 재개 가능한 상태 파일은 저장소 밖에 두고, 실패하면 같은 명령을 다시 실행하세요.

## 원격 MCP 클라이언트 연결

`https://your-worker.example.workers.dev/mcp`를 Streamable HTTP 엔드포인트로 사용합니다. 클라이언트는 OAuth 2.1(동적 등록, PKCE)로 인증하며, 인증 페이지에서 메모리 API 키를 입력하거나 키를 Bearer 자격 증명으로 보냅니다. 도구를 쓸지는 모델이 정하므로, 필요할 때는 검색이나 저장을 명시적으로 요청하세요.

## 메모리 동작

- **검색:** `search_memory`는 세션을 가로질러 검색합니다. 결과는 `getDocument`로 읽고, `listTopics`, `listDocuments`, `listMemories`로 둘러봅니다.
- **자동 리콜:** 기본값은 꺼짐입니다. `recallScope: session`은 이 세션의 레코드만 주입하고, `recallScope: all`은 모든 세션을 검색합니다. 기본값은 3,000 UTF-16 단위 이내의 레코드 3개입니다.
- **캡처:** 완료된 각 턴은 안전한 재시도와 함께 저장됩니다. 일반적인 비밀 값은 가려지지만, 민감한 내용을 가리기 기능에 의존하지 마세요.
- **체크포인트:** 프로젝트는 매일 또는 `consolidate_memory`로 통합됩니다. 원본은 항상 보존됩니다.

## 메모리 정리

[organize-memory 스킬](skills/organize-memory/SKILL.md)을 사용합니다(예: "최근 7일의 메모리를 정리해 줘"). 소유자 API 키로 `remnifold memory-organize prepare|lookup|commit|sources`를 제한된 배치로 실행하며, 원본은 삭제하지 않습니다.

## 1.x 이름에서 업그레이드

`kagayoi-memory`, `cloudflare-supermemory`, `remnifold` Codex 플러그인을 제거하고 앱을 설치하세요. 이전 구성 파일과 환경 변수는 계속 읽힙니다. `remnifold setup`을 실행하면 `remnifold.json`이 기록됩니다.

## 소개

Remnifold는 호스팅된 Supermemory와 독립된 자체 API를 구현하며, Codex 내장 메모리 파일을 절대 건드리지 않습니다. 아키텍처: [DESIGN.md](https://github.com/1llum1n4t1s/remnifold/blob/main/DESIGN.md). 기여: [AGENTS.md](https://github.com/1llum1n4t1s/remnifold/blob/main/AGENTS.md).

[MIT License](LICENSE)에 따라 라이선스가 부여됩니다.
