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
  <sub><a href="../../README.md">English</a> · <a href="./README.zh-CN.md">简体中文</a> · <a href="./README.zh-TW.md">繁體中文</a> · <a href="./README.ja.md">日本語</a> · <a href="./README.ko.md">한국어</a> · <a href="./README.es.md">Español</a> · <a href="./README.de.md">Deutsch</a> · <a href="./README.fr.md">Français</a> · <strong>Português</strong> · <a href="./README.ar.md">العربية</a></sub>
</p>

<p align="center">
  <strong>O espaço de trabalho de programação multiagente.</strong>
</p>

## Agradecimentos ao Codeg

O Heph Work é baseado no [Codeg](https://github.com/spacering-net/codeg) e modifica seu código-fonte. Agradecemos à equipe e a todas as pessoas que contribuíram com o Codeg por essa base.

<p align="center"><a href="https://github.com/Bayes-Cluster/heph-work/releases/latest"><strong>Baixar o Heph Work</strong></a></p>

## Recursos

- **Sessões e colaboração.** Importe, pesquise e retome sessões, delegue com `@` e execute tarefas em árvores de trabalho independentes do Git.
- **Área de trabalho.** As sete visualizações principais são Conversas, Automações, Tarefas a fazer, Painel do repositório, Canvas infinito, Engenharia de harness e Computação.
- **Next-Hephaestus.** Use o painel de Computação para acompanhar jobs e fluxos de trabalho, gerenciar DevPods e abrir terminais neles. Os terminais interativos exigem a CLI `heph` do Next-Hephaestus na máquina que executa o backend. O caminho do executável pode ser definido nas configurações de Computação.
- **Uso do computador (versão prévia).** No aplicativo para desktop, os agentes podem visualizar e interagir com as janelas que você compartilha e autoriza.
- **Canais de chat.** Continue as conversas pelo Telegram, Lark (Feishu) e WeChat. [Modo de tópicos do Telegram](../chat-channels/telegram-topic-mode.md).

## Agentes compatíveis

O Heph Work inclui dez agentes integrados.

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

Com **Agente ACP personalizado (Custom ACP Agent)**, adicione agentes compatíveis com o [protocolo ACP](https://agentclientprotocol.com) pelo registro público ou cole a configuração de distribuição em JSON.

## Instalação

### Desktop

Baixe o instalador para macOS, Windows ou Linux na [página de versões](https://github.com/Bayes-Cluster/heph-work/releases/latest).

### Servidor independente

Instale e inicie o servidor no Linux ou macOS.

```bash
curl -fsSL https://raw.githubusercontent.com/Bayes-Cluster/heph-work/main/install.sh | bash
HEPH_WORK_STATIC_DIR=/usr/local/share/heph-work/web heph-work-server
```

No Windows, use o PowerShell.

```powershell
irm https://raw.githubusercontent.com/Bayes-Cluster/heph-work/main/install.ps1 | iex
$env:HEPH_WORK_STATIC_DIR = "$env:LOCALAPPDATA\heph-work-server\web"
heph-work-server
```

### Docker

Use o Docker Compose para compilar e iniciar o servidor a partir do repositório.

```bash
git clone https://github.com/Bayes-Cluster/heph-work.git
cd heph-work
docker compose up -d --build
```

Se houver uma imagem pré-compilada para sua plataforma, você também pode executá-la diretamente.

```bash
docker run -d -p 3080:3080 -v heph-work-data:/data ghcr.io/bayes-cluster/heph-work:latest
```

Abra `http://<host>:3080` no navegador e informe o token de acesso exibido na inicialização. No Docker Compose, consulte `docker compose logs heph-work`. Para escolher seu próprio token, defina `HEPH_WORK_TOKEN`. O servidor independente também aceita `HEPH_WORK_HOST`, `HEPH_WORK_PORT`, `HEPH_WORK_DATA_DIR` e `HEPH_WORK_STATIC_DIR`.

## Documentação e contribuições

Instale o Node.js 24, pnpm, Rust e as dependências do Tauri 2 para sua plataforma. Execute `pnpm install` e depois `pnpm tauri dev`. No macOS, execute `pnpm tauri build --bundles dmg` para gerar uma imagem de disco local.

Consulte os [links do aplicativo desktop](../url-scheme.md), a [autenticação por proxy](../proxy-auth.md), a [privacidade](../CLIENT-PRIVACY.md) e o [guia de desenvolvimento](../../AGENTS.md). Relate problemas e sugestões no [GitHub Issues](https://github.com/Bayes-Cluster/heph-work/issues).

## Licença

Apache-2.0. Consulte [LICENSE](../../LICENSE).
