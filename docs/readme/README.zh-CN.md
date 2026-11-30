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
  <sub><a href="../../README.md">English</a> · <strong>简体中文</strong> · <a href="./README.zh-TW.md">繁體中文</a> · <a href="./README.ja.md">日本語</a> · <a href="./README.ko.md">한국어</a> · <a href="./README.es.md">Español</a> · <a href="./README.de.md">Deutsch</a> · <a href="./README.fr.md">Français</a> · <a href="./README.pt.md">Português</a> · <a href="./README.ar.md">العربية</a></sub>
</p>

<p align="center">
  <strong>多智能体编码工作台。</strong>
</p>

## 鸣谢 Codeg

Heph Work 基于 [Codeg](https://github.com/spacering-net/codeg) 构建，并在其源代码上进行了修改。感谢 Codeg 团队和所有贡献者为这个项目打下基础。

<p align="center"><a href="https://github.com/Bayes-Cluster/heph-work/releases/latest"><strong>下载 Heph Work</strong></a></p>

## 功能

- **会话与协作。** 导入、搜索和续接会话，用 `@` 向其他智能体委派任务，并在独立的 Git 工作树中运行任务。
- **工作台。** 七个主要视图包括会话、自动化、待办任务、仓库面板、无限画布、驾驭工程和计算。
- **Next-Hephaestus。** 在计算面板查看作业和工作流、管理 DevPod，并打开 DevPod 终端。交互式终端需要在运行后端的主机上安装 Next-Hephaestus 的 `heph` CLI。可在计算设置中指定可执行文件路径。
- **电脑操作（预览）。** 在桌面版中，智能体可以查看你共享的窗口，并在获得许可后操作这些窗口。
- **聊天渠道。** 通过 Telegram、飞书（Lark）和微信继续对话。参见 [Telegram 话题模式](../chat-channels/telegram-topic-mode.md)。

## 支持的智能体

Heph Work 内置十个智能体。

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

通过**自定义 ACP 智能体（Custom ACP Agent）**功能，从公开的 [ACP](https://agentclientprotocol.com) 注册表选择智能体，或粘贴其 JSON 分发配置。

## 安装

### 桌面端

在[发布页面](https://github.com/Bayes-Cluster/heph-work/releases/latest)下载 macOS、Windows 或 Linux 安装包。

### 独立服务器

在 Linux 或 macOS 上安装并启动服务器。

```bash
curl -fsSL https://raw.githubusercontent.com/Bayes-Cluster/heph-work/main/install.sh | bash
HEPH_WORK_STATIC_DIR=/usr/local/share/heph-work/web heph-work-server
```

在 Windows 上使用 PowerShell。

```powershell
irm https://raw.githubusercontent.com/Bayes-Cluster/heph-work/main/install.ps1 | iex
$env:HEPH_WORK_STATIC_DIR = "$env:LOCALAPPDATA\heph-work-server\web"
heph-work-server
```

### Docker

使用 Docker Compose 从仓库源码构建并启动服务器。

```bash
git clone https://github.com/Bayes-Cluster/heph-work.git
cd heph-work
docker compose up -d --build
```

如果有适用于当前平台的预构建镜像，也可以直接运行。

```bash
docker run -d -p 3080:3080 -v heph-work-data:/data ghcr.io/bayes-cluster/heph-work:latest
```

在浏览器中打开 `http://<host>:3080`，输入服务器启动时输出的访问令牌。使用 Docker Compose 时，可通过 `docker compose logs heph-work` 查看。设置 `HEPH_WORK_TOKEN` 可自行指定令牌。 独立服务器还支持 `HEPH_WORK_HOST`、`HEPH_WORK_PORT`、`HEPH_WORK_DATA_DIR` 和 `HEPH_WORK_STATIC_DIR`。

## 文档与贡献

安装 Node.js 24、pnpm、Rust 和当前平台所需的 Tauri 2 依赖。依次运行 `pnpm install` 和 `pnpm tauri dev`。在 macOS 上，运行 `pnpm tauri build --bundles dmg` 生成本地磁盘映像。

参见[桌面链接](../url-scheme.md)、[代理认证](../proxy-auth.md)、[隐私](../CLIENT-PRIVACY.md)和[开发指南](../../AGENTS.md)。请在 [GitHub Issues](https://github.com/Bayes-Cluster/heph-work/issues) 提交问题和建议。

## 许可证

Apache-2.0，详见 [LICENSE](../../LICENSE)。
