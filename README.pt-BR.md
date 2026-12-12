[English](README.md) | [日本語](README.ja.md) | [简体中文](README.zh-CN.md) | [繁體中文](README.zh-TW.md) | [한국어](README.ko.md) | [Español](README.es.md) | [Français](README.fr.md) | [Deutsch](README.de.md) | [Português (Brasil)](README.pt-BR.md)

# Remnifold

Um servidor de memória Cloudflare auto-hospedado, com acesso MCP remoto e um app local independente que relembra o histórico de implementação entre pastas de projeto no Claude Code e no Codex.

O trabalho concluído é salvo em uma coleção compartilhada, com a pasta do projeto como procedência. A recuperação pesquisa todos os espaços de memória em uma única solicitação, injeta um índice conciso e permite que o assistente abra um registro de origem via MCP antes de reutilizá-lo.

## Requisitos

- **App local:** um executável nativo para Windows x64, macOS Apple Silicon ou Linux x64/ARM64. Não é necessário Node.js nem sistema de plugins.
- **Servidor:** sua própria conta Cloudflare com Workers, D1, Vectorize e Workers AI. O uso é cobrado nessa conta.

## Instalar o app local

O Setup não precisa de conta do GitHub, mantém-se atualizado e registra o Claude Code e o Codex quando os encontra.

- **Windows x64:** execute o [`RemnifoldApp-win-Setup.exe`](https://remnifold-updates.kagayoi.com/velopack/RemnifoldApp-win-Setup.exe) assinado; não são necessários direitos de administrador.
- **macOS Apple Silicon:** abra o `RemnifoldApp-osx-Setup.pkg` assinado e notarizado.
- **Linux:** mantenha `RemnifoldApp-linux-<x64|arm64>.AppImage` em um local permanente, torne-o executável e execute-o uma vez.

A rota estrita `remnifold install` está congelada na 1.0.32; execute o Setup para versões mais recentes.

Conecte-se ao seu servidor e informe a chave de API no prompt oculto (`--force` atualiza uma conexão existente):

```sh
remnifold setup --base-url https://your-worker.example.workers.dev
```

Execute a ferramenta MCP `whoAmI` para verificar. `remnifold import --limit 10` mostra uma prévia da importação de sessões do Codex; adicione `--apply` para enviar registros sanitizados.

## Criar ou atualizar um servidor

Forneça um token de API da Cloudflare por `CLOUDFLARE_API_TOKEN` ou `--token-stdin` e visualize com uma descoberta somente leitura:

```sh
remnifold server-setup --account-id <account-id>
```

Para uma instalação existente, passe `--config <existing-jsonc-path>` e confira se o plano reutiliza seus recursos; nunca crie um servidor substituto para uma atualização. Depois forneça a chave existente por `REMNIFOLD_API_KEY` e aplique:

```sh
remnifold server-setup --account-id <account-id> --apply --location apac
```

`--apply` cria os recursos ausentes, aplica migrações D1 apenas aditivas, implanta o Worker e verifica o acesso MCP. Atualize o servidor antes dos clientes. Mantenha o arquivo de estado retomável fora do repositório e execute o mesmo comando de novo após uma falha.

## Conectar um cliente MCP remoto

Use `https://your-worker.example.workers.dev/mcp` como endpoint Streamable HTTP. Os clientes se autenticam com OAuth 2.1 (registro dinâmico, PKCE) informando a chave de API de memória na página de autorização, ou enviam a chave como credencial Bearer. O uso de ferramentas fica a critério do modelo; por isso, peça explicitamente para pesquisar ou salvar quando necessário.

## Comportamento da memória

- **Busca:** `search_memory` pesquisa entre sessões; leia os resultados com `getDocument` e navegue com `listTopics`, `listDocuments` ou `listMemories`.
- **Recuperação automática:** desativada por padrão. `recallScope: session` injeta apenas os registros desta sessão; `recallScope: all` pesquisa todas as sessões. O padrão são três registros dentro de 3.000 unidades UTF-16.
- **Captura:** cada turno concluído é salvo com novas tentativas seguras. Segredos comuns são ocultados, mas não confie na ocultação para conteúdo sensível.
- **Checkpoints:** os projetos são consolidados diariamente ou com `consolidate_memory`. Os originais são sempre mantidos.

## Organização da memória

Use a [skill organize-memory](skills/organize-memory/SKILL.md), por exemplo "organize a memória dos últimos 7 dias". Ela executa `remnifold memory-organize prepare|lookup|commit|sources` com a chave de API do proprietário em lotes limitados e nunca apaga os originais.

## Atualização a partir dos nomes da 1.x

Remova qualquer plugin do Codex `kagayoi-memory`, `cloudflare-supermemory` ou `remnifold` e instale o app. Os arquivos de configuração e as variáveis de ambiente anteriores ainda são lidos; execute `remnifold setup` para gravar `remnifold.json`.

## Sobre

O Remnifold implementa sua própria API, independente do Supermemory hospedado, e nunca toca nos arquivos de memória integrados do Codex. Arquitetura: [DESIGN.md](https://github.com/1llum1n4t1s/remnifold/blob/main/DESIGN.md). Contribuição: [AGENTS.md](https://github.com/1llum1n4t1s/remnifold/blob/main/AGENTS.md).

Licenciado sob a [MIT License](LICENSE).
