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
  <sub><a href="../../README.md">English</a> · <a href="./README.zh-CN.md">简体中文</a> · <a href="./README.zh-TW.md">繁體中文</a> · <strong>日本語</strong> · <a href="./README.ko.md">한국어</a> · <a href="./README.es.md">Español</a> · <a href="./README.de.md">Deutsch</a> · <a href="./README.fr.md">Français</a> · <a href="./README.pt.md">Português</a> · <a href="./README.ar.md">العربية</a></sub>
</p>

<p align="center">
  <strong>マルチエージェント・コーディングワークスペース。</strong>
</p>

## Codeg への謝辞

Heph Work は [Codeg](https://github.com/spacering-net/codeg) を基に、そのソースコードに変更を加えたプロジェクトです。土台を築いた Codeg チームとコントリビューターの皆さまに感謝します。

<p align="center"><a href="https://github.com/Bayes-Cluster/heph-work/releases/latest"><strong>Heph Work をダウンロード</strong></a></p>

## 機能

- **セッションと共同作業。** セッションを取り込み、検索、再開できます。`@` で別のエージェントに作業を委任し、タスクを個別の Git ワークツリーで実行できます。
- **ワークベンチ。** 主なビューは、会話、オートメーション、ToDo タスク、リポジトリパネル、無限キャンバス、ハーネスエンジニアリング、コンピュートの 7 つです。
- **Next-Hephaestus。** コンピュートパネルでジョブとワークフローを確認し、DevPod を管理して、その中でターミナルを開けます。対話型ターミナルには、バックエンドを実行するホストに Next-Hephaestus の CLI `heph` が必要です。実行ファイルのパスはコンピュート設定で指定できます。
- **コンピューター操作（プレビュー）。** デスクトップアプリでは、エージェントが共有ウィンドウを閲覧し、許可した範囲で操作できます。
- **チャットチャネル。** Telegram、Lark（飛書）、WeChat でも会話を続けられます。[Telegram トピックモード](../chat-channels/telegram-topic-mode.md)。

## 対応エージェント

Heph Work には 10 種類のエージェントが組み込まれています。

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

**カスタム ACP エージェント (Custom ACP Agent)** 機能では、公開の [ACP](https://agentclientprotocol.com) レジストリからエージェントを選ぶか、配布設定の JSON を貼り付けて追加できます。

## インストール

### デスクトップ

macOS、Windows、Linux 用のインストーラーを[リリースページ](https://github.com/Bayes-Cluster/heph-work/releases/latest)からダウンロードします。

### スタンドアロンサーバー

Linux または macOS でサーバーをインストールして起動します。

```bash
curl -fsSL https://raw.githubusercontent.com/Bayes-Cluster/heph-work/main/install.sh | bash
HEPH_WORK_STATIC_DIR=/usr/local/share/heph-work/web heph-work-server
```

Windows では PowerShell を使用します。

```powershell
irm https://raw.githubusercontent.com/Bayes-Cluster/heph-work/main/install.ps1 | iex
$env:HEPH_WORK_STATIC_DIR = "$env:LOCALAPPDATA\heph-work-server\web"
heph-work-server
```

### Docker

Docker Compose を使って、リポジトリからサーバーをビルドして起動できます。

```bash
git clone https://github.com/Bayes-Cluster/heph-work.git
cd heph-work
docker compose up -d --build
```

お使いのプラットフォーム向けにビルド済みイメージが提供されている場合は、直接起動することもできます。

```bash
docker run -d -p 3080:3080 -v heph-work-data:/data ghcr.io/bayes-cluster/heph-work:latest
```

ブラウザーで `http://<host>:3080` を開き、起動時に表示されるアクセストークンを入力します。Docker Compose では `docker compose logs heph-work` で確認できます。任意のトークンを使う場合は `HEPH_WORK_TOKEN` を設定します。 スタンドアロンサーバーでは `HEPH_WORK_HOST`、`HEPH_WORK_PORT`、`HEPH_WORK_DATA_DIR`、`HEPH_WORK_STATIC_DIR` も設定できます。

## ドキュメントとコントリビューション

Node.js 24、pnpm、Rust と、使用するプラットフォームに必要な Tauri 2 の依存関係をインストールします。`pnpm install`、`pnpm tauri dev` の順に実行します。macOS では `pnpm tauri build --bundles dmg` でローカルのディスクイメージを作成できます。

[デスクトップリンク](../url-scheme.md)、[プロキシ認証](../proxy-auth.md)、[プライバシー](../CLIENT-PRIVACY.md)、[開発ガイド](../../AGENTS.md)を参照してください。不具合や提案は [GitHub Issues](https://github.com/Bayes-Cluster/heph-work/issues) から報告できます。

## ライセンス

Apache-2.0。[LICENSE](../../LICENSE) を参照してください。
