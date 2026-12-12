[English](README.md) | [日本語](README.ja.md) | [简体中文](README.zh-CN.md) | [繁體中文](README.zh-TW.md) | [한국어](README.ko.md) | [Español](README.es.md) | [Français](README.fr.md) | [Deutsch](README.de.md) | [Português (Brasil)](README.pt-BR.md)

# Remnifold

Un serveur de mémoire Cloudflare auto-hébergé, avec accès MCP distant et une application locale autonome qui rappelle l'historique d'implémentation entre les dossiers de projet dans Claude Code et Codex.

Le travail terminé est enregistré dans une collection partagée, avec son dossier de projet comme provenance. Le rappel interroge tous les espaces mémoire en une seule requête, injecte un index concis et permet à l'assistant d'ouvrir un enregistrement source via MCP avant de le réutiliser.

## Prérequis

- **Application locale :** un exécutable natif unique pour Windows x64, macOS Apple Silicon ou Linux x64/ARM64. Ni Node.js ni système de plugins n'est nécessaire.
- **Serveur :** votre propre compte Cloudflare avec Workers, D1, Vectorize et Workers AI. L'utilisation est facturée à ce compte.

## Installer l'application locale

Setup ne nécessite pas de compte GitHub, se maintient à jour et enregistre Claude Code et Codex lorsqu'il les trouve.

- **Windows x64 :** exécutez le [`RemnifoldApp-win-Setup.exe`](https://remnifold-updates.kagayoi.com/velopack/RemnifoldApp-win-Setup.exe) signé ; aucun droit d'administrateur n'est requis.
- **macOS Apple Silicon :** ouvrez le `RemnifoldApp-osx-Setup.pkg` signé et notarisé.
- **Linux :** conservez `RemnifoldApp-linux-<x64|arm64>.AppImage` dans un emplacement permanent, rendez-le exécutable et lancez-le une fois.

La voie stricte `remnifold install` est figée à la 1.0.32 ; lancez Setup pour les versions plus récentes.

Connectez-vous à votre serveur et saisissez la clé d'API à l'invite masquée (`--force` met à jour une connexion existante) :

```sh
remnifold setup --base-url https://your-worker.example.workers.dev
```

Exécutez l'outil MCP `whoAmI` pour vérifier. `remnifold import --limit 10` affiche un aperçu de l'importation des sessions Codex ; ajoutez `--apply` pour envoyer les enregistrements assainis.

## Créer ou mettre à jour un serveur

Fournissez un jeton d'API Cloudflare via `CLOUDFLARE_API_TOKEN` ou `--token-stdin` et prévisualisez avec une découverte en lecture seule :

```sh
remnifold server-setup --account-id <account-id>
```

Pour une installation existante, passez `--config <existing-jsonc-path>` et vérifiez que le plan réutilise vos ressources ; ne créez jamais de serveur de remplacement pour une mise à niveau. Fournissez ensuite la clé existante via `REMNIFOLD_API_KEY` et appliquez :

```sh
remnifold server-setup --account-id <account-id> --apply --location apac
```

`--apply` crée les ressources manquantes, applique les migrations D1 purement additives, déploie le Worker et vérifie l'accès MCP. Mettez le serveur à jour avant les clients. Conservez le fichier d'état reprenable en dehors du dépôt et relancez la même commande après un échec.

## Connecter un client MCP distant

Utilisez `https://your-worker.example.workers.dev/mcp` comme point de terminaison Streamable HTTP. Les clients s'authentifient avec OAuth 2.1 (enregistrement dynamique, PKCE) en saisissant la clé d'API mémoire sur la page d'autorisation, ou envoient la clé comme identifiant Bearer. L'usage des outils dépend du modèle ; demandez donc explicitement de rechercher ou d'enregistrer si nécessaire.

## Comportement de la mémoire

- **Recherche :** `search_memory` recherche entre les sessions ; lisez les résultats avec `getDocument` et parcourez avec `listTopics`, `listDocuments` ou `listMemories`.
- **Rappel automatique :** désactivé par défaut. `recallScope: session` n'injecte que les enregistrements de cette session ; `recallScope: all` interroge toutes les sessions. Par défaut, trois enregistrements dans la limite de 3 000 unités UTF-16.
- **Capture :** chaque tour terminé est enregistré avec des nouvelles tentatives sûres. Les secrets courants sont masqués, mais ne comptez pas sur le masquage pour du contenu sensible.
- **Points de contrôle :** les projets sont consolidés chaque jour ou avec `consolidate_memory`. Les originaux sont toujours conservés.

## Organisation de la mémoire

Utilisez la [compétence organize-memory](skills/organize-memory/SKILL.md), par exemple « organise la mémoire des 7 derniers jours ». Elle exécute `remnifold memory-organize prepare|lookup|commit|sources` avec la clé d'API propriétaire par lots bornés et ne supprime jamais les originaux.

## Migration depuis les noms de la 1.x

Supprimez tout plugin Codex `kagayoi-memory`, `cloudflare-supermemory` ou `remnifold` et installez l'application. Les anciens fichiers de configuration et variables d'environnement sont toujours lus ; exécutez `remnifold setup` pour écrire `remnifold.json`.

## À propos

Remnifold implémente sa propre API, indépendante de Supermemory hébergé, et ne touche jamais aux fichiers de mémoire intégrés de Codex. Architecture : [DESIGN.md](https://github.com/1llum1n4t1s/remnifold/blob/main/DESIGN.md). Contribution : [AGENTS.md](https://github.com/1llum1n4t1s/remnifold/blob/main/AGENTS.md).

Distribué sous [MIT License](LICENSE).
