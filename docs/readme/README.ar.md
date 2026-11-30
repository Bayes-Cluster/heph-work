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
  <sub><a href="../../README.md">English</a> · <a href="./README.zh-CN.md">简体中文</a> · <a href="./README.zh-TW.md">繁體中文</a> · <a href="./README.ja.md">日本語</a> · <a href="./README.ko.md">한국어</a> · <a href="./README.es.md">Español</a> · <a href="./README.de.md">Deutsch</a> · <a href="./README.fr.md">Français</a> · <a href="./README.pt.md">Português</a> · <strong>العربية</strong></sub>
</p>

<p align="center">
  <strong>مساحة العمل البرمجية متعددة الوكلاء.</strong>
</p>

## شكر وتقدير لمشروع Codeg

بُني Heph Work على مشروع [Codeg](https://github.com/spacering-net/codeg) مع تعديلات على شفرته المصدرية. نشكر فريق Codeg وجميع المساهمين فيه على وضع الأساس لهذا المشروع.

<p align="center"><a href="https://github.com/Bayes-Cluster/heph-work/releases/latest"><strong>تنزيل Heph Work</strong></a></p>

## المزايا

- **الجلسات والتعاون.** استورد الجلسات وابحث فيها واستأنفها، وفوّض العمل إلى وكلاء آخرين باستخدام `@`، وشغّل المهام في أشجار عمل Git منفصلة.
- **مساحة العمل.** تضم سبع واجهات رئيسية هي المحادثات، والأتمتة، والمهام قيد الانتظار، ولوحة المستودع، واللوحة اللانهائية، وهندسة Harness، والحوسبة.
- **Next-Hephaestus.** تعرض لوحة الحوسبة مهام التشغيل وسير العمل، وتتيح إدارة وحدات DevPod وفتح طرفيات فيها. تتطلب الطرفيات التفاعلية تثبيت أداة سطر الأوامر `heph` الخاصة بـ Next-Hephaestus على المضيف الذي يشغّل الواجهة الخلفية. يمكنك تحديد مسار الملف التنفيذي في إعدادات الحوسبة.
- **استخدام الكمبيوتر (معاينة).** في تطبيق سطح المكتب، يمكن للوكلاء عرض النوافذ التي تشاركها والتفاعل معها بإذنك.
- **قنوات الدردشة.** واصل المحادثات عبر Telegram وLark (Feishu) وWeChat. راجع [وضع المواضيع في Telegram](../chat-channels/telegram-topic-mode.md).

## الوكلاء المدعومون

يضم Heph Work عشرة وكلاء مدمجين.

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

تتيح ميزة **وكيل ACP مخصص (Custom ACP Agent)** إضافة وكيل من سجل [ACP](https://agentclientprotocol.com) العام أو لصق إعدادات توزيعه بصيغة JSON.

## التثبيت

### سطح المكتب

نزّل مثبّت macOS أو Windows أو Linux من [صفحة الإصدارات](https://github.com/Bayes-Cluster/heph-work/releases/latest).

### الخادم المستقل

ثبّت الخادم وشغّله على Linux أو macOS.

```bash
curl -fsSL https://raw.githubusercontent.com/Bayes-Cluster/heph-work/main/install.sh | bash
HEPH_WORK_STATIC_DIR=/usr/local/share/heph-work/web heph-work-server
```

استخدم PowerShell على Windows.

```powershell
irm https://raw.githubusercontent.com/Bayes-Cluster/heph-work/main/install.ps1 | iex
$env:HEPH_WORK_STATIC_DIR = "$env:LOCALAPPDATA\heph-work-server\web"
heph-work-server
```

### Docker

استخدم Docker Compose لبناء الخادم من المستودع وتشغيله.

```bash
git clone https://github.com/Bayes-Cluster/heph-work.git
cd heph-work
docker compose up -d --build
```

إذا توفرت صورة جاهزة لمنصتك، يمكنك تشغيلها مباشرةً أيضًا.

```bash
docker run -d -p 3080:3080 -v heph-work-data:/data ghcr.io/bayes-cluster/heph-work:latest
```

افتح `http://<host>:3080` في متصفحك وأدخل رمز الوصول الذي يظهر عند بدء تشغيل الخادم. في Docker Compose، استخدم `docker compose logs heph-work` للاطلاع عليه. يمكنك تحديد رمزك عبر `HEPH_WORK_TOKEN`. يدعم الخادم المستقل أيضًا `HEPH_WORK_HOST` و`HEPH_WORK_PORT` و`HEPH_WORK_DATA_DIR` و`HEPH_WORK_STATIC_DIR`.

## الوثائق والمساهمة

ثبّت Node.js 24 وpnpm وRust ومتطلبات Tauri 2 الخاصة بمنصتك. شغّل `pnpm install` ثم `pnpm tauri dev`. على macOS، شغّل `pnpm tauri build --bundles dmg` لإنشاء صورة قرص محلية.

راجع [روابط تطبيق سطح المكتب](../url-scheme.md) و[مصادقة الوكيل](../proxy-auth.md) و[الخصوصية](../CLIENT-PRIVACY.md) و[دليل التطوير](../../AGENTS.md). يمكنك الإبلاغ عن الأخطاء أو تقديم الاقتراحات في [GitHub Issues](https://github.com/Bayes-Cluster/heph-work/issues).

## الترخيص

Apache-2.0. راجع [LICENSE](../../LICENSE).
