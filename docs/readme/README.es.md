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
  <sub><a href="../../README.md">English</a> · <a href="./README.zh-CN.md">简体中文</a> · <a href="./README.zh-TW.md">繁體中文</a> · <a href="./README.ja.md">日本語</a> · <a href="./README.ko.md">한국어</a> · <strong>Español</strong> · <a href="./README.de.md">Deutsch</a> · <a href="./README.fr.md">Français</a> · <a href="./README.pt.md">Português</a> · <a href="./README.ar.md">العربية</a></sub>
</p>

<p align="center">
  <strong>El espacio de trabajo de programación multiagente.</strong>
</p>

## Agradecimientos a Codeg

Heph Work se basa en [Codeg](https://github.com/spacering-net/codeg) y modifica su código fuente. Gracias a su equipo y a todas las personas que contribuyeron a Codeg por sentar las bases.

<p align="center"><a href="https://github.com/Bayes-Cluster/heph-work/releases/latest"><strong>Descargar Heph Work</strong></a></p>

## Características

- **Sesiones y colaboración.** Importa, busca y reanuda sesiones, delega en otros agentes con `@` y ejecuta tareas en árboles de trabajo de Git independientes.
- **Banco de trabajo.** Las siete vistas principales son Conversaciones, Automatizaciones, Tareas pendientes, Panel del repositorio, Lienzo infinito, Ingeniería de harness y Cómputo.
- **Next-Hephaestus.** El panel de Cómputo permite consultar trabajos y flujos, administrar DevPods y abrir terminales en ellos. Los terminales interactivos requieren la CLI `heph` de Next-Hephaestus en el equipo que ejecuta el backend. Puedes configurar la ruta del ejecutable en los ajustes de Cómputo.
- **Uso del ordenador (vista previa).** En la aplicación de escritorio, los agentes pueden ver las ventanas compartidas e interactuar con ellas con tu permiso.
- **Canales de chat.** Continúa las conversaciones por Telegram, Lark (Feishu) y WeChat. [Modo de temas de Telegram](../chat-channels/telegram-topic-mode.md).

## Agentes compatibles

Heph Work incluye diez agentes integrados.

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

Con **Agente ACP personalizado (Custom ACP Agent)** puedes añadir agentes del [protocolo ACP](https://agentclientprotocol.com) desde el registro público o pegar su configuración de distribución en JSON.

## Instalación

### Escritorio

Descarga el instalador de macOS, Windows o Linux desde la [página de versiones](https://github.com/Bayes-Cluster/heph-work/releases/latest).

### Servidor independiente

Instala e inicia el servidor en Linux o macOS.

```bash
curl -fsSL https://raw.githubusercontent.com/Bayes-Cluster/heph-work/main/install.sh | bash
HEPH_WORK_STATIC_DIR=/usr/local/share/heph-work/web heph-work-server
```

En Windows, usa PowerShell.

```powershell
irm https://raw.githubusercontent.com/Bayes-Cluster/heph-work/main/install.ps1 | iex
$env:HEPH_WORK_STATIC_DIR = "$env:LOCALAPPDATA\heph-work-server\web"
heph-work-server
```

### Docker

Con Docker Compose puedes compilar e iniciar el servidor desde el repositorio.

```bash
git clone https://github.com/Bayes-Cluster/heph-work.git
cd heph-work
docker compose up -d --build
```

Si hay una imagen precompilada para tu plataforma, también puedes ejecutarla directamente.

```bash
docker run -d -p 3080:3080 -v heph-work-data:/data ghcr.io/bayes-cluster/heph-work:latest
```

Abre `http://<host>:3080` en el navegador e introduce el token de acceso que aparece al iniciar el servidor. Con Docker Compose, puedes verlo con `docker compose logs heph-work`. Para definir tu propio token, usa `HEPH_WORK_TOKEN`. El servidor independiente también admite `HEPH_WORK_HOST`, `HEPH_WORK_PORT`, `HEPH_WORK_DATA_DIR` y `HEPH_WORK_STATIC_DIR`.

## Documentación y contribuciones

Instala Node.js 24, pnpm, Rust y las dependencias de Tauri 2 para tu plataforma. Ejecuta `pnpm install` y luego `pnpm tauri dev`. En macOS, ejecuta `pnpm tauri build --bundles dmg` para crear una imagen de disco local.

Consulta los [enlaces de escritorio](../url-scheme.md), la [autenticación mediante proxy](../proxy-auth.md), la [política de privacidad](../CLIENT-PRIVACY.md) y la [guía de desarrollo](../../AGENTS.md). Comparte errores o sugerencias en [GitHub Issues](https://github.com/Bayes-Cluster/heph-work/issues).

## Licencia

Apache-2.0. Consulta [LICENSE](../../LICENSE).
