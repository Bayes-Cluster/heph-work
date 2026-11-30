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
  <sub><a href="../../README.md">English</a> · <a href="./README.zh-CN.md">简体中文</a> · <a href="./README.zh-TW.md">繁體中文</a> · <a href="./README.ja.md">日本語</a> · <a href="./README.ko.md">한국어</a> · <a href="./README.es.md">Español</a> · <a href="./README.de.md">Deutsch</a> · <strong>Français</strong> · <a href="./README.pt.md">Português</a> · <a href="./README.ar.md">العربية</a></sub>
</p>

<p align="center">
  <strong>L'espace de travail de programmation multi-agents.</strong>
</p>

## Remerciements à Codeg

Heph Work s’appuie sur [Codeg](https://github.com/spacering-net/codeg) et en modifie le code source. Merci à l’équipe de Codeg et à toutes les personnes qui ont contribué au projet.

<p align="center"><a href="https://github.com/Bayes-Cluster/heph-work/releases/latest"><strong>Télécharger Heph Work</strong></a></p>

## Fonctionnalités

- **Sessions et collaboration.** Importez, recherchez et reprenez des sessions, déléguez avec `@` et exécutez des tâches dans des arbres de travail Git distincts.
- **Espace de travail.** Les sept vues principales sont Conversations, Automatisations, Tâches à faire, Panneau du dépôt, Canevas infini, Ingénierie du harness et Calcul.
- **Next-Hephaestus.** Le panneau Calcul permet de consulter les tâches et les workflows, de gérer les DevPods et d’y ouvrir des terminaux. Les terminaux interactifs nécessitent la CLI `heph` de Next-Hephaestus sur la machine qui exécute le backend. Le chemin de l’exécutable se configure dans les paramètres de Calcul.
- **Contrôle de l’ordinateur (aperçu).** Dans l’application de bureau, les agents peuvent consulter les fenêtres partagées et interagir avec elles avec votre autorisation.
- **Canaux de discussion.** Poursuivez les conversations via Telegram, Lark (Feishu) et WeChat. [Mode sujets de Telegram](../chat-channels/telegram-topic-mode.md).

## Agents pris en charge

Heph Work intègre dix agents.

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

Avec **Agent ACP personnalisé (Custom ACP Agent)**, ajoutez un agent compatible avec le [protocole ACP](https://agentclientprotocol.com) depuis le registre public ou collez sa configuration de distribution au format JSON.

## Installation

### Bureau

Téléchargez le programme d’installation pour macOS, Windows ou Linux sur la [page des versions](https://github.com/Bayes-Cluster/heph-work/releases/latest).

### Serveur autonome

Installez et démarrez le serveur sous Linux ou macOS.

```bash
curl -fsSL https://raw.githubusercontent.com/Bayes-Cluster/heph-work/main/install.sh | bash
HEPH_WORK_STATIC_DIR=/usr/local/share/heph-work/web heph-work-server
```

Sous Windows, utilisez PowerShell.

```powershell
irm https://raw.githubusercontent.com/Bayes-Cluster/heph-work/main/install.ps1 | iex
$env:HEPH_WORK_STATIC_DIR = "$env:LOCALAPPDATA\heph-work-server\web"
heph-work-server
```

### Docker

Docker Compose permet de construire et de démarrer le serveur à partir du dépôt.

```bash
git clone https://github.com/Bayes-Cluster/heph-work.git
cd heph-work
docker compose up -d --build
```

Si une image précompilée est disponible pour votre plateforme, vous pouvez aussi la lancer directement.

```bash
docker run -d -p 3080:3080 -v heph-work-data:/data ghcr.io/bayes-cluster/heph-work:latest
```

Ouvrez `http://<host>:3080` dans un navigateur et saisissez le jeton d’accès affiché au démarrage. Avec Docker Compose, utilisez `docker compose logs heph-work` pour le retrouver. Définissez `HEPH_WORK_TOKEN` pour choisir votre propre jeton. Le serveur autonome accepte aussi `HEPH_WORK_HOST`, `HEPH_WORK_PORT`, `HEPH_WORK_DATA_DIR` et `HEPH_WORK_STATIC_DIR`.

## Documentation et contributions

Installez Node.js 24, pnpm, Rust et les dépendances Tauri 2 de votre plateforme. Exécutez `pnpm install`, puis `pnpm tauri dev`. Sur macOS, exécutez `pnpm tauri build --bundles dmg` pour créer une image disque locale.

Consultez les [liens de l’application de bureau](../url-scheme.md), l’[authentification par proxy](../proxy-auth.md), la [confidentialité](../CLIENT-PRIVACY.md) et le [guide de développement](../../AGENTS.md). Signalez un problème ou une suggestion dans [GitHub Issues](https://github.com/Bayes-Cluster/heph-work/issues).

## Licence

Apache-2.0. Voir [LICENSE](../../LICENSE).
