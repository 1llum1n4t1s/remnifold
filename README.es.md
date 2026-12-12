[English](README.md) | [日本語](README.ja.md) | [简体中文](README.zh-CN.md) | [繁體中文](README.zh-TW.md) | [한국어](README.ko.md) | [Español](README.es.md) | [Français](README.fr.md) | [Deutsch](README.de.md) | [Português (Brasil)](README.pt-BR.md)

# Remnifold

Un servidor de memoria de Cloudflare autoalojado, con acceso MCP remoto y una aplicación local independiente que recuerda el historial de implementación entre carpetas de proyecto en Claude Code y Codex.

El trabajo completado se guarda en una colección compartida con su carpeta de proyecto como procedencia. La recuperación busca en todos los espacios de memoria en una sola solicitud, inyecta un índice conciso y permite al asistente abrir un registro de origen mediante MCP antes de reutilizarlo.

## Requisitos

- **Aplicación local:** un ejecutable nativo para Windows x64, macOS Apple Silicon o Linux x64/ARM64. No hacen falta Node.js ni un sistema de plugins.
- **Servidor:** su propia cuenta de Cloudflare con Workers, D1, Vectorize y Workers AI. El uso se factura a esa cuenta.

## Instalar la aplicación local

Setup no necesita una cuenta de GitHub, se mantiene actualizado y registra Claude Code y Codex cuando los encuentra.

- **Windows x64:** ejecute el [`RemnifoldApp-win-Setup.exe`](https://remnifold-updates.kagayoi.com/velopack/RemnifoldApp-win-Setup.exe) firmado; no se necesitan derechos de administrador.
- **macOS Apple Silicon:** abra el `RemnifoldApp-osx-Setup.pkg` firmado y notarizado.
- **Linux:** conserve `RemnifoldApp-linux-<x64|arm64>.AppImage` en una ubicación permanente, hágalo ejecutable y ejecútelo una vez.

La ruta estricta `remnifold install` está congelada en la 1.0.32; ejecute Setup para versiones más recientes.

Conéctese a su servidor e introduzca la clave de API en el aviso oculto (`--force` actualiza una conexión existente):

```sh
remnifold setup --base-url https://your-worker.example.workers.dev
```

Ejecute la herramienta MCP `whoAmI` para verificar. `remnifold import --limit 10` muestra una vista previa de la importación de sesiones de Codex; añada `--apply` para subir registros depurados.

## Crear o actualizar un servidor

Proporcione un token de API de Cloudflare mediante `CLOUDFLARE_API_TOKEN` o `--token-stdin` y previsualice con un descubrimiento de solo lectura:

```sh
remnifold server-setup --account-id <account-id>
```

Para una instalación existente, pase `--config <existing-jsonc-path>` y compruebe que el plan reutiliza sus recursos; nunca cree un servidor de reemplazo para una actualización. Luego proporcione la clave existente mediante `REMNIFOLD_API_KEY` y aplique:

```sh
remnifold server-setup --account-id <account-id> --apply --location apac
```

`--apply` crea los recursos que faltan, aplica migraciones de D1 solo aditivas, despliega el Worker y verifica el acceso MCP. Actualice el servidor antes que los clientes. Mantenga el archivo de estado reanudable fuera del repositorio y vuelva a ejecutar el mismo comando tras un fallo.

## Conectar un cliente MCP remoto

Use `https://your-worker.example.workers.dev/mcp` como endpoint Streamable HTTP. Los clientes se autentican con OAuth 2.1 (registro dinámico, PKCE) introduciendo la clave de API de memoria en la página de autorización, o envían la clave como credencial Bearer. El uso de herramientas depende del modelo, así que pida explícitamente buscar o guardar cuando haga falta.

## Comportamiento de la memoria

- **Búsqueda:** `search_memory` busca entre sesiones; lea los resultados con `getDocument` y explore con `listTopics`, `listDocuments` o `listMemories`.
- **Recuperación automática:** desactivada por defecto. `recallScope: session` inyecta solo los registros de esta sesión; `recallScope: all` busca en todas las sesiones. El valor por defecto son tres registros dentro de 3.000 unidades UTF-16.
- **Captura:** cada turno completado se guarda con reintentos seguros. Los secretos comunes se ocultan, pero no confíe en la ocultación para contenido sensible.
- **Puntos de control:** los proyectos se consolidan a diario o con `consolidate_memory`. Los originales siempre se conservan.

## Organización de la memoria

Use la [habilidad organize-memory](skills/organize-memory/SKILL.md), por ejemplo "organiza la memoria de los últimos 7 días". Ejecuta `remnifold memory-organize prepare|lookup|commit|sources` con la clave de API del propietario en lotes acotados y nunca borra los originales.

## Actualización desde los nombres de 1.x

Elimine cualquier plugin de Codex `kagayoi-memory`, `cloudflare-supermemory` o `remnifold` e instale la aplicación. Los antiguos archivos de configuración y variables de entorno se siguen leyendo; ejecute `remnifold setup` para escribir `remnifold.json`.

## Acerca de

Remnifold implementa su propia API, independiente de Supermemory alojado, y nunca toca los archivos de memoria integrados de Codex. Arquitectura: [DESIGN.md](https://github.com/1llum1n4t1s/remnifold/blob/main/DESIGN.md). Contribuciones: [AGENTS.md](https://github.com/1llum1n4t1s/remnifold/blob/main/AGENTS.md).

Con licencia [MIT License](LICENSE).
