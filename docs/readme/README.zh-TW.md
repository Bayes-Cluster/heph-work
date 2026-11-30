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
  <sub><a href="../../README.md">English</a> · <a href="./README.zh-CN.md">简体中文</a> · <strong>繁體中文</strong> · <a href="./README.ja.md">日本語</a> · <a href="./README.ko.md">한국어</a> · <a href="./README.es.md">Español</a> · <a href="./README.de.md">Deutsch</a> · <a href="./README.fr.md">Français</a> · <a href="./README.pt.md">Português</a> · <a href="./README.ar.md">العربية</a></sub>
</p>

<p align="center">
  <strong>多智慧體編碼工作台。</strong>
</p>

## 致謝 Codeg

Heph Work 以 [Codeg](https://github.com/spacering-net/codeg) 為基礎，並修改了其原始碼。感謝 Codeg 團隊與所有貢獻者為這個專案奠定基礎。

<p align="center"><a href="https://github.com/Bayes-Cluster/heph-work/releases/latest"><strong>下載 Heph Work</strong></a></p>

## 功能

- **對話與協作。** 匯入、搜尋與接續對話，用 `@` 將工作委派給其他智慧體，並在獨立的 Git 工作樹中執行任務。
- **工作台。** 七個主要檢視包括對話、自動化、待辦任務、儲存庫面板、無限畫布、駕馭工程與運算。
- **Next-Hephaestus。** 在運算面板檢視作業與工作流程、管理 DevPod，並開啟 DevPod 終端機。互動式終端機需要在執行後端的主機上安裝 Next-Hephaestus 的 `heph` CLI。可在運算設定中指定執行檔路徑。
- **電腦操作（預覽）。** 在桌面版中，智慧體可檢視你分享的視窗，並在取得允許後操作這些視窗。
- **聊天頻道。** 透過 Telegram、Lark（飛書）和 WeChat 接續對話。請參閱 [Telegram 主題模式](../chat-channels/telegram-topic-mode.md)。

## 支援的智慧體

Heph Work 內建十個智慧體。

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

透過**自訂 ACP 智慧體（Custom ACP Agent）**功能，可從公開的 [ACP](https://agentclientprotocol.com) 登錄選擇智慧體，或貼上其 JSON 發佈設定。

## 安裝

### 桌面版

在[版本發布頁面](https://github.com/Bayes-Cluster/heph-work/releases/latest)下載 macOS、Windows 或 Linux 安裝程式。

### 獨立伺服器

在 Linux 或 macOS 安裝並啟動伺服器。

```bash
curl -fsSL https://raw.githubusercontent.com/Bayes-Cluster/heph-work/main/install.sh | bash
HEPH_WORK_STATIC_DIR=/usr/local/share/heph-work/web heph-work-server
```

在 Windows 使用 PowerShell。

```powershell
irm https://raw.githubusercontent.com/Bayes-Cluster/heph-work/main/install.ps1 | iex
$env:HEPH_WORK_STATIC_DIR = "$env:LOCALAPPDATA\heph-work-server\web"
heph-work-server
```

### Docker

使用 Docker Compose 從儲存庫原始碼建置並啟動伺服器。

```bash
git clone https://github.com/Bayes-Cluster/heph-work.git
cd heph-work
docker compose up -d --build
```

如果有適用於目前平台的預先建置映像檔，也可以直接執行。

```bash
docker run -d -p 3080:3080 -v heph-work-data:/data ghcr.io/bayes-cluster/heph-work:latest
```

在瀏覽器開啟 `http://<host>:3080`，輸入伺服器啟動時顯示的存取權杖。使用 Docker Compose 時，可用 `docker compose logs heph-work` 查看。若要自行指定權杖，請設定 `HEPH_WORK_TOKEN`。 獨立伺服器也支援 `HEPH_WORK_HOST`、`HEPH_WORK_PORT`、`HEPH_WORK_DATA_DIR` 和 `HEPH_WORK_STATIC_DIR`。

## 文件與貢獻

安裝 Node.js 24、pnpm、Rust 及目前平台所需的 Tauri 2 相依套件。依序執行 `pnpm install` 和 `pnpm tauri dev`。在 macOS 上，執行 `pnpm tauri build --bundles dmg` 可建立本機磁碟映像。

請參閱[桌面連結](../url-scheme.md)、[代理驗證](../proxy-auth.md)、[隱私](../CLIENT-PRIVACY.md)與[開發指南](../../AGENTS.md)。歡迎在 [GitHub Issues](https://github.com/Bayes-Cluster/heph-work/issues) 提交問題與建議。

## 授權

Apache-2.0，詳見 [LICENSE](../../LICENSE)。
