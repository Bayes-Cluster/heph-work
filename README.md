<h1 align="center">
  <img src="./public/icon.svg" alt="Heph Work logo" width="64" align="absmiddle" /> 
  <br>
    Heph Work
  <br>
</h1>

<p align="center">
  <a href="https://github.com/Bayes-Cluster/heph-work/releases/latest"><img src="https://img.shields.io/github/v/release/Bayes-Cluster/heph-work?style=flat" alt="Latest release" /></a>
  <a href="https://github.com/Bayes-Cluster/heph-work"><img src="https://img.shields.io/github/stars/Bayes-Cluster/heph-work?style=flat" alt="GitHub stars" /></a>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-blue?style=flat" alt="Apache 2.0 license" /></a>
</p>

<p align="center">
  <sub><strong>English</strong> · <a href="./docs/readme/README.zh-CN.md">简体中文</a> · <a href="./docs/readme/README.zh-TW.md">繁體中文</a> · <a href="./docs/readme/README.ja.md">日本語</a> · <a href="./docs/readme/README.ko.md">한국어</a> · <a href="./docs/readme/README.es.md">Español</a> · <a href="./docs/readme/README.de.md">Deutsch</a> · <a href="./docs/readme/README.fr.md">Français</a> · <a href="./docs/readme/README.pt.md">Português</a> · <a href="./docs/readme/README.ar.md">العربية</a></sub>
</p>

Heph Work is a multi-agent coding workbench for working with AI coding agents, reviewing their changes, and managing Next-Hephaestus compute. Run it as a desktop app or self-host it on a server or with Docker.

[Download Heph Work](https://github.com/Bayes-Cluster/heph-work/releases/latest) · [Report an issue](https://github.com/Bayes-Cluster/heph-work/issues)

## Acknowledgments

Heph Work is built upon and modified from [Codeg](https://github.com/spacering-net/codeg). Thank you to the Codeg maintainers and contributors for building the original multi-agent workbench and sharing it under the Apache 2.0 license.

Thanks also to the projects behind agent integration, skills, Office previews, structured replies, and Computer Use. [Agent Client Protocol](https://agentclientprotocol.com/) · [Superpowers](https://github.com/obra/superpowers) · [scientific-agent-skills](https://github.com/K-Dense-AI/scientific-agent-skills) · [OfficeCLI](https://github.com/iOfficeAI/OfficeCLI) · [json-render](https://github.com/vercel-labs/json-render) · [cua-driver](https://github.com/trycua/cua)

## Workbench

- **Conversations** brings agent sessions together. Import, search, and resume session history, delegate work with `@` mentions, and review changes alongside the file editor, Git tools, and terminals.
- **Automations** runs saved prompts on demand or on a schedule.
- **To-dos** queues tasks for agents to run in isolated Git worktrees.
- **Repository panel** surfaces issues, pull requests, and checks from connected Git hosting services.
- **Infinite Canvas** arranges conversations, files, terminals, and notes on a shared board.
- **Harness Engineering** manages agent skills and MCP tools.
- **Compute** manages Next-Hephaestus jobs, DevPods, and workflows. Connect your Next-Hephaestus account to inspect resources and open an interactive terminal in a DevPod from the workbench.

DevPod terminals require the Next-Hephaestus `heph` CLI on the backend host. You can configure the executable path in Compute settings.

**Computer Use** (preview) lets agents interact with desktop windows you share. **Chat Channels** connects agents to Telegram, Lark (Feishu), and WeChat. See [Telegram topic setup](./docs/chat-channels/telegram-topic-mode.md) and [desktop URL scheme](./docs/url-scheme.md).

## Supported Agents

The ten built-in agents are Claude Code, Codex, OpenCode, Kimi Code, [MiniMax Code](./docs/agents/minimax-code.md), Grok, Cursor, DeepSeek Harness, Google Antigravity, and [ZCode](./docs/agents/zcode.md). Use **Custom ACP Agent** in Settings to add compatible agents through the public [Agent Client Protocol](https://agentclientprotocol.com/) registry or an ACP distribution JSON.

## Install

### Desktop

Download a macOS, Windows, or Linux installer from [Heph Work Releases](https://github.com/Bayes-Cluster/heph-work/releases/latest).

### Standalone Server

On Linux or macOS, install the server and start it.

```bash
curl -fsSL https://raw.githubusercontent.com/Bayes-Cluster/heph-work/main/install.sh | bash
HEPH_WORK_STATIC_DIR=/usr/local/share/heph-work/web heph-work-server
```

On Windows, run these commands in PowerShell.

```powershell
irm https://raw.githubusercontent.com/Bayes-Cluster/heph-work/main/install.ps1 | iex
$env:HEPH_WORK_STATIC_DIR = "$env:LOCALAPPDATA\heph-work-server\web"
heph-work-server
```

### Docker

Build and start the Compose service from the repository root.

```bash
git clone https://github.com/Bayes-Cluster/heph-work.git
cd heph-work
docker compose up -d --build
```

If a prebuilt image is available for your platform, you can also run it directly.

```bash
docker run -d -p 3080:3080 -v heph-work-data:/data ghcr.io/bayes-cluster/heph-work:latest
```

Open `http://localhost:3080` on the server host. Use the token printed on startup (run `docker compose logs heph-work` for Docker) or set `HEPH_WORK_TOKEN` before starting the service. The standalone server also accepts `HEPH_WORK_HOST`, `HEPH_WORK_PORT`, `HEPH_WORK_DATA_DIR`, and `HEPH_WORK_STATIC_DIR`. See [reverse-proxy authentication](./docs/proxy-auth.md) for trusted JWT assertions.

## Develop

Install Node.js 24, pnpm, Rust, and the platform dependencies for Tauri 2. Then run `pnpm install` and `pnpm tauri dev`. On macOS, run `pnpm tauri build --bundles dmg` to build a local disk image. See the [engineering guide](./AGENTS.md) for test commands and architecture, and the [macOS signing guide](./docs/releasing/macos-signing.md) for distribution builds.

## License

[Apache License 2.0](./LICENSE).
