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
  <sub><a href="../../README.md">English</a> · <a href="./README.zh-CN.md">简体中文</a> · <a href="./README.zh-TW.md">繁體中文</a> · <a href="./README.ja.md">日本語</a> · <strong>한국어</strong> · <a href="./README.es.md">Español</a> · <a href="./README.de.md">Deutsch</a> · <a href="./README.fr.md">Français</a> · <a href="./README.pt.md">Português</a> · <a href="./README.ar.md">العربية</a></sub>
</p>

<p align="center">
  <strong>멀티 에이전트 코딩 워크스페이스.</strong>
</p>

## Codeg에 감사드립니다

Heph Work는 [Codeg](https://github.com/spacering-net/codeg)를 기반으로 소스 코드를 수정한 프로젝트입니다. 토대를 마련해 준 Codeg 팀과 모든 기여자에게 감사드립니다.

<p align="center"><a href="https://github.com/Bayes-Cluster/heph-work/releases/latest"><strong>Heph Work 다운로드</strong></a></p>

## 주요 기능

- **세션과 협업.** 세션을 가져오고 검색하거나 이어서 작업할 수 있습니다. `@`로 다른 에이전트에 작업을 위임하고 별도의 Git 워크트리에서 실행할 수 있습니다.
- **워크벤치.** 주요 화면 7개는 대화, 자동화, 할 일, 리포지토리 패널, 무한 캔버스, 하네스 엔지니어링, 컴퓨팅입니다.
- **Next-Hephaestus.** 컴퓨팅 패널에서 작업과 워크플로를 확인하고 DevPod를 관리하며 DevPod 터미널을 열 수 있습니다. 대화형 터미널을 사용하려면 백엔드를 실행하는 호스트에 Next-Hephaestus CLI `heph`가 필요합니다. 컴퓨팅 설정에서 실행 파일 경로를 지정할 수 있습니다.
- **컴퓨터 사용(미리 보기).** 데스크톱 앱에서 에이전트는 공유한 창을 볼 수 있으며, 사용자가 허용하면 해당 창을 조작할 수 있습니다.
- **채팅 채널.** Telegram, Lark(Feishu), WeChat에서도 대화를 이어갈 수 있습니다. [Telegram 토픽 모드](../chat-channels/telegram-topic-mode.md).

## 지원 에이전트

Heph Work에는 에이전트 10개가 기본으로 포함되어 있습니다.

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

**사용자 지정 ACP 에이전트(Custom ACP Agent)** 기능에서 공개 [ACP](https://agentclientprotocol.com) 레지스트리의 에이전트를 선택하거나 배포 설정 JSON을 붙여 넣어 추가할 수 있습니다.

## 설치

### 데스크톱

[릴리스 페이지](https://github.com/Bayes-Cluster/heph-work/releases/latest)에서 macOS, Windows, Linux용 설치 프로그램을 내려받으세요.

### 독립 실행형 서버

Linux 또는 macOS에서 서버를 설치하고 실행하세요.

```bash
curl -fsSL https://raw.githubusercontent.com/Bayes-Cluster/heph-work/main/install.sh | bash
HEPH_WORK_STATIC_DIR=/usr/local/share/heph-work/web heph-work-server
```

Windows에서는 PowerShell을 사용하세요.

```powershell
irm https://raw.githubusercontent.com/Bayes-Cluster/heph-work/main/install.ps1 | iex
$env:HEPH_WORK_STATIC_DIR = "$env:LOCALAPPDATA\heph-work-server\web"
heph-work-server
```

### Docker

Docker Compose를 사용해 저장소의 소스에서 서버를 빌드하고 실행할 수 있습니다.

```bash
git clone https://github.com/Bayes-Cluster/heph-work.git
cd heph-work
docker compose up -d --build
```

사용 중인 플랫폼에 미리 빌드된 이미지가 있다면 바로 실행할 수도 있습니다.

```bash
docker run -d -p 3080:3080 -v heph-work-data:/data ghcr.io/bayes-cluster/heph-work:latest
```

브라우저에서 `http://<host>:3080`을 열고 시작 시 출력된 액세스 토큰을 입력하세요. Docker Compose에서는 `docker compose logs heph-work`로 확인할 수 있습니다. 직접 토큰을 지정하려면 `HEPH_WORK_TOKEN`을 설정하세요. 독립 실행형 서버는 `HEPH_WORK_HOST`, `HEPH_WORK_PORT`, `HEPH_WORK_DATA_DIR`, `HEPH_WORK_STATIC_DIR`도 지원합니다.

## 문서와 기여

Node.js 24, pnpm, Rust와 플랫폼에 필요한 Tauri 2 의존성을 설치하세요. `pnpm install`을 실행한 뒤 `pnpm tauri dev`를 실행하세요. macOS에서 로컬 디스크 이미지를 만들려면 `pnpm tauri build --bundles dmg`를 실행하세요.

[데스크톱 링크](../url-scheme.md), [프록시 인증](../proxy-auth.md), [개인정보 보호](../CLIENT-PRIVACY.md), [개발 안내서](../../AGENTS.md)를 참고하세요. 버그나 제안은 [GitHub Issues](https://github.com/Bayes-Cluster/heph-work/issues)에 등록할 수 있습니다.

## 라이선스

Apache-2.0. [LICENSE](../../LICENSE)를 참고하세요.
