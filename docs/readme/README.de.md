<h1 align="center">
  <img src="../../public/icon.svg" alt="Heph Work logo" width="64" align="absmiddle" /> 
  <br>
    Heph Work
  <br>
</h1>

<p align="center">
  <a href="https://github.com/Bayes-Cluster/heph-work/releases/latest"><img src="https://img.shields.io/github/v/release/Bayes-Cluster/heph-work?style=flat" alt="Latest release" /></a>
  <a href="https://github.com/Bayes-Cluster/heph-work"><img src="https://img.shields.io/github/stars/Bayes-Cluster/heph-work?style=flat" alt="GitHub stars" /></a>
  <a href="../../LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-blue?style=flat" alt="Apache 2.0 license" /></a>
</p>

<p align="center">
  <sub><a href="../../README.md">English</a> · <a href="./README.zh-CN.md">简体中文</a> · <a href="./README.zh-TW.md">繁體中文</a> · <a href="./README.ja.md">日本語</a> · <a href="./README.ko.md">한국어</a> · <a href="./README.es.md">Español</a> · <strong>Deutsch</strong> · <a href="./README.fr.md">Français</a> · <a href="./README.pt.md">Português</a> · <a href="./README.ar.md">العربية</a></sub>
</p>

<p align="center">
  <strong>Der Multi-Agent-Coding-Workspace.</strong>
</p>

## Danksagung an Codeg

Heph Work baut auf [Codeg](https://github.com/spacering-net/codeg) auf und entwickelt dessen Quellcode weiter. Vielen Dank an das Codeg-Team und alle Mitwirkenden für diese Grundlage.

<p align="center"><a href="https://github.com/Bayes-Cluster/heph-work/releases/latest"><strong>Heph Work herunterladen</strong></a></p>

## Funktionen

- **Sitzungen und Zusammenarbeit.** Importiere, durchsuche und setze Sitzungen fort, delegiere mit `@` an andere Agenten und führe Aufgaben in eigenen Git-Worktrees aus.
- **Workbench.** Die sieben Hauptansichten sind Unterhaltungen, Automatisierungen, To-dos, Repository-Panel, Unendlicher Canvas, Harness Engineering und Compute.
- **Next-Hephaestus.** Das Compute-Panel zeigt Aufträge und Workflows an, verwaltet DevPods und öffnet Terminals direkt in ihnen. Interaktive Terminals benötigen die Next-Hephaestus-CLI `heph` auf dem Backend-Host. Den Pfad zur ausführbaren Datei kannst du in den Compute-Einstellungen festlegen.
- **Computer Use (Vorschau).** In der Desktop-App können Agenten freigegebene Fenster ansehen und mit deiner Erlaubnis bedienen.
- **Chat-Kanäle.** Setze Unterhaltungen über Telegram, Lark (Feishu) und WeChat fort. [Telegram-Themenmodus](../chat-channels/telegram-topic-mode.md).

## Unterstützte Agenten

Heph Work enthält zehn integrierte Agenten.

- Claude Code
- Codex
- OpenCode
- Kimi Code
- Grok
- Cursor
- DeepSeek Harness
- Google Antigravity
- [ZCode](../agents/zcode.md)
- [MiniMax Code](../agents/minimax-code.md)

Mit **Benutzerdefinierter ACP-Agent (Custom ACP Agent)** kannst du Agenten aus der öffentlichen [ACP-Registry](https://agentclientprotocol.com) hinzufügen oder ihre Distributionsdaten als JSON einfügen.

## Installation

### Desktop

Lade das Installationspaket für macOS, Windows oder Linux von der [Release-Seite](https://github.com/Bayes-Cluster/heph-work/releases/latest) herunter.

### Eigenständiger Server

Installiere und starte den Server unter Linux oder macOS.

```bash
curl -fsSL https://raw.githubusercontent.com/Bayes-Cluster/heph-work/main/install.sh | bash
HEPH_WORK_STATIC_DIR=/usr/local/share/heph-work/web heph-work-server
```

Unter Windows mit PowerShell.

```powershell
irm https://raw.githubusercontent.com/Bayes-Cluster/heph-work/main/install.ps1 | iex
$env:HEPH_WORK_STATIC_DIR = "$env:LOCALAPPDATA\heph-work-server\web"
heph-work-server
```

### Docker

Mit Docker Compose kannst du den Server aus dem Repository bauen und starten.

```bash
git clone https://github.com/Bayes-Cluster/heph-work.git
cd heph-work
docker compose up -d --build
```

Falls für deine Plattform ein fertiges Image verfügbar ist, kannst du es auch direkt starten.

```bash
docker run -d -p 3080:3080 -v heph-work-data:/data ghcr.io/bayes-cluster/heph-work:latest
```

Öffne `http://<host>:3080` im Browser und gib das Zugriffstoken ein, das beim Start ausgegeben wird. Bei Docker Compose findest du es mit `docker compose logs heph-work`. Mit `HEPH_WORK_TOKEN` legst du ein eigenes Token fest. Der eigenständige Server unterstützt außerdem `HEPH_WORK_HOST`, `HEPH_WORK_PORT`, `HEPH_WORK_DATA_DIR` und `HEPH_WORK_STATIC_DIR`.

## Dokumentation und Mitarbeit

Installiere Node.js 24, pnpm, Rust und die für deine Plattform benötigten Tauri-2-Abhängigkeiten. Führe `pnpm install` und danach `pnpm tauri dev` aus. Unter macOS erstellt `pnpm tauri build --bundles dmg` ein lokales Disk-Image.

Siehe [Desktop-Links](../url-scheme.md), [Proxy-Authentifizierung](../proxy-auth.md), [Datenschutz](../CLIENT-PRIVACY.md) und [Entwicklungsanleitung](../../AGENTS.md). Fehler und Vorschläge kannst du in den [GitHub Issues](https://github.com/Bayes-Cluster/heph-work/issues) melden.

## Lizenz

Apache-2.0. Siehe [LICENSE](../../LICENSE).
