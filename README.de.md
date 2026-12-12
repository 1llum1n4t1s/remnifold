[English](README.md) | [日本語](README.ja.md) | [简体中文](README.zh-CN.md) | [繁體中文](README.zh-TW.md) | [한국어](README.ko.md) | [Español](README.es.md) | [Français](README.fr.md) | [Deutsch](README.de.md) | [Português (Brasil)](README.pt-BR.md)

# Remnifold

Ein selbst gehosteter Cloudflare-Memory-Server mit Remote-MCP-Zugriff und eine eigenständige lokale App, die in Claude Code und Codex die Implementierungshistorie über Projektordner hinweg abruft.

Abgeschlossene Arbeit wird in einer gemeinsamen Sammlung mit ihrem Projektordner als Herkunft gespeichert. Der Abruf durchsucht alle Speicherbereiche in einer einzigen Anfrage, fügt einen knappen Index ein und lässt den Assistenten vor der Wiederverwendung einen Quelldatensatz über MCP öffnen.

## Voraussetzungen

- **Lokale App:** eine native ausführbare Datei für Windows x64, macOS Apple Silicon oder Linux x64/ARM64. Weder Node.js noch ein Plugin-System ist nötig.
- **Server:** Ihr eigenes Cloudflare-Konto mit Workers, D1, Vectorize und Workers AI. Die Nutzung wird diesem Konto in Rechnung gestellt.

## Die lokale App installieren

Setup benötigt kein GitHub-Konto, hält sich selbst aktuell und registriert Claude Code und Codex, wenn es sie findet.

- **Windows x64:** Führen Sie die signierte [`RemnifoldApp-win-Setup.exe`](https://remnifold-updates.kagayoi.com/velopack/RemnifoldApp-win-Setup.exe) aus; Administratorrechte sind nicht nötig.
- **macOS Apple Silicon:** Öffnen Sie die signierte und notarisierte `RemnifoldApp-osx-Setup.pkg`.
- **Linux:** Legen Sie `RemnifoldApp-linux-<x64|arm64>.AppImage` an einem dauerhaften Ort ab, machen Sie sie ausführbar und starten Sie sie einmal.

Der strikte Weg `remnifold install` ist bei 1.0.32 eingefroren; für neuere Versionen führen Sie Setup aus.

Verbinden Sie sich mit Ihrem Server und geben Sie den API-Schlüssel an der verdeckten Eingabeaufforderung ein (`--force` aktualisiert eine bestehende Verbindung):

```sh
remnifold setup --base-url https://your-worker.example.workers.dev
```

Führen Sie zur Überprüfung das MCP-Tool `whoAmI` aus. `remnifold import --limit 10` zeigt eine Vorschau des Imports von Codex-Sitzungen; mit `--apply` werden bereinigte Datensätze hochgeladen.

## Einen Server erstellen oder aktualisieren

Geben Sie ein Cloudflare-API-Token über `CLOUDFLARE_API_TOKEN` oder `--token-stdin` an und sehen Sie sich per schreibgeschützter Erkundung eine Vorschau an:

```sh
remnifold server-setup --account-id <account-id>
```

Übergeben Sie bei einer bestehenden Installation `--config <existing-jsonc-path>` und prüfen Sie, dass der Plan Ihre Ressourcen wiederverwendet; erstellen Sie für ein Upgrade niemals einen Ersatzserver. Geben Sie dann den vorhandenen Schlüssel über `REMNIFOLD_API_KEY` an und wenden Sie an:

```sh
remnifold server-setup --account-id <account-id> --apply --location apac
```

`--apply` legt fehlende Ressourcen an, wendet rein additive D1-Migrationen an, stellt den Worker bereit und prüft den MCP-Zugriff. Aktualisieren Sie den Server vor den Clients. Halten Sie die fortsetzbare Zustandsdatei außerhalb des Repositorys und führen Sie nach einem Fehler denselben Befehl erneut aus.

## Einen Remote-MCP-Client verbinden

Verwenden Sie `https://your-worker.example.workers.dev/mcp` als Streamable-HTTP-Endpunkt. Clients authentifizieren sich per OAuth 2.1 (dynamische Registrierung, PKCE), indem sie den Memory-API-Schlüssel auf der Autorisierungsseite eingeben, oder senden den Schlüssel als Bearer-Zugangsdaten. Die Nutzung von Tools liegt beim Modell; bitten Sie daher bei Bedarf ausdrücklich um Suchen oder Speichern.

## Speicherverhalten

- **Suche:** `search_memory` durchsucht Sitzungen übergreifend; lesen Sie Ergebnisse mit `getDocument` und stöbern Sie mit `listTopics`, `listDocuments` oder `listMemories`.
- **Automatischer Abruf:** standardmäßig aus. `recallScope: session` fügt nur die Datensätze dieser Sitzung ein; `recallScope: all` durchsucht jede Sitzung. Standard sind drei Datensätze innerhalb von 3.000 UTF-16-Einheiten.
- **Erfassung:** Jeder abgeschlossene Turn wird mit sicheren Wiederholungen gespeichert. Gängige Geheimnisse werden geschwärzt, verlassen Sie sich bei sensiblen Inhalten aber nicht darauf.
- **Checkpoints:** Projekte werden täglich oder mit `consolidate_memory` konsolidiert. Originale bleiben immer erhalten.

## Speicherorganisation

Verwenden Sie den [organize-memory-Skill](skills/organize-memory/SKILL.md), zum Beispiel „organisiere die Erinnerungen der letzten 7 Tage“. Er führt `remnifold memory-organize prepare|lookup|commit|sources` mit dem Owner-API-Schlüssel in begrenzten Stapeln aus und löscht nie Originale.

## Umstieg von den Namen der 1.x

Entfernen Sie jedes Codex-Plugin `kagayoi-memory`, `cloudflare-supermemory` oder `remnifold` und installieren Sie die App. Frühere Konfigurationsdateien und Umgebungsvariablen werden weiterhin gelesen; führen Sie `remnifold setup` aus, um `remnifold.json` zu schreiben.

## Über das Projekt

Remnifold implementiert eine eigene API, unabhängig vom gehosteten Supermemory, und berührt niemals die in Codex integrierten Memory-Dateien. Architektur: [DESIGN.md](https://github.com/1llum1n4t1s/remnifold/blob/main/DESIGN.md). Mitwirken: [AGENTS.md](https://github.com/1llum1n4t1s/remnifold/blob/main/AGENTS.md).

Lizenziert unter der [MIT License](LICENSE).
