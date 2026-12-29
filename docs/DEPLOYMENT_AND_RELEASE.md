# Build, Verification & Deployment Guide

## 1. Prerequisites (Windows 10/11 Build Machine)

- **Rust** (`stable-x86_64-pc-windows-msvc`, 1.78+)
- **Visual Studio Build Tools 2019/2022** with C++ x64/x86 build tools
- **Node.js** 18+ (for `@tauri-apps/cli` packaging and web-companion unit tests)
- **WebView2 Runtime** (pre-installed on Windows 11 and modern Windows 10)

---

## 2. Desktop Application (`/desktop-app`)

### Run Rust Telemetry & Logic Tests
```powershell
cd desktop-app\src-tauri
cargo test
```

### Build UAC-Elevated Release Executable & NSIS/MSI Installer
```powershell
cd desktop-app
npm install
npm run tauri:build
```
Outputs are generated under `desktop-app/src-tauri/target/release/`:
- `battery-health-checker.exe` (with embedded `requireAdministrator` + `PerMonitorV2` manifest)
- `bundle/nsis/Battery Health Checker_<version>_x64-setup.exe`
- `bundle/msi/Battery Health Checker_<version>_x64_en-US.msi`

### Build Portable `.zip` + SHA-256 Checksums
```powershell
cd desktop-app
powershell -ExecutionPolicy Bypass -File .\scripts\build-portable.ps1
```
Generates `desktop-app/dist/Battery-Health-Checker-Portable-win64.zip` and `checksums-sha256.txt`.

### Non-Elevated (`--no-admin`) Build Variant (Optional)
```powershell
$env:NO_ADMIN_MANIFEST = "1"
cargo build --release --manifest-path desktop-app/src-tauri/Cargo.toml
```
Launch with `--no-admin` to force non-privileged mode (`GetSystemPowerStatus` + user-dir `powercfg` + `HKCU\...\Run` auto-start).

---

## 3. Web Companion (`/web-companion`)

### Run Client-Side Parser Unit Tests
```powershell
node --test web-companion/tests/parser.test.mjs
```

### Configure GitHub Releases Target
Edit `GITHUB_REPO` in [`web-companion/js/config.js`](../web-companion/js/config.js):
```js
export const GITHUB_REPO = "YOUR_GITHUB_USERNAME/YOUR_REPO";
```

### Static Deployment
- **Vercel:** `npx vercel --prod web-companion` (uses `web-companion/vercel.json`)
- **Firebase Hosting:** `firebase deploy --only hosting` (from `web-companion/firebase.json`)
- **GitHub Pages:** Publish the `web-companion/` directory directly (no build step required).
