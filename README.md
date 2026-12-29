# Battery Health Checker & Power Diagnostics Suite

A clean-room, high-accuracy, privacy-first Windows 10/11 battery telemetry and diagnostics suite built as a monorepo with two deliverables:

1. **`/desktop-app`** — An ultra-lightweight **Tauri v2 (Rust + Vanilla HTML/CSS/JS)** Windows desktop utility using a **Tiered Windows Telemetry Engine** (Win32 Battery IOCTLs, `CallNtPowerInformation` fallback, COM WMI cross-verification, and `powercfg /batteryreport /xml`), UAC elevation with `--no-admin` graceful fallback, Windows Task Scheduler auto-start (`/RL HIGHEST`), Toast notifications, System Tray background mode, and JSON/CSV/HTML report export.
2. **`/web-companion`** — A zero-backend static companion website featuring a GitHub Releases download portal, a 100% client-side drag-and-drop `batteryreport.xml` / `battery-report.html` analyzer (`DOMParser` + Canvas charts), and an optional `navigator.getBattery()` live preview pill.
3. **`/docs`** — Shared metric formulas, edge-case specifications, Windows diagnostic error codes (`0x422`), and build/deployment instructions.

---

## Monorepo Structure

```text
├── desktop-app/
│   ├── package.json
│   ├── scripts/
│   │   └── build-portable.ps1
│   ├── ui/                        # Vanilla HTML5/CSS3/ES6+ frontend
│   └── src-tauri/                 # Rust backend + Win32/WMI/powercfg engine + UAC manifest
├── web-companion/                 # Zero-backend static site + local browser analyzer
│   ├── index.html
│   ├── css/styles.css
│   ├── js/
│   ├── samples/mock-batteryreport.xml
│   └── tests/parser.test.mjs
└── docs/
    ├── METRICS_AND_FORMULAS.md
    ├── WINDOWS_DIAGNOSTICS.md
    └── DEPLOYMENT_AND_RELEASE.md
```

## Quick Start

### 1. Run Desktop Unit Tests & Check Build
```powershell
cd desktop-app\src-tauri
cargo test
cargo check
```

### 2. Run Desktop App (Dev Mode)
```powershell
cd desktop-app
npm install
npm run tauri:dev
```
For non-elevated fallback testing (without UAC prompt, using `NO_ADMIN_MANIFEST=1` during dev/test):
```powershell
$env:NO_ADMIN_MANIFEST = "1"
cargo run --manifest-path desktop-app/src-tauri/Cargo.toml -- --no-admin
```

### 3. Run Web Companion Tests & Local Preview
```powershell
node --test web-companion/tests/parser.test.mjs
npx serve web-companion
```

> **Configuration:** Set your GitHub repository slug (`owner/repo`) in [`web-companion/js/config.js`](web-companion/js/config.js) and [`desktop-app/src-tauri/src/config.rs`](desktop-app/src-tauri/src/config.rs) before publishing releases.
