# Spec 001 — Workspace Copy Repair: Battery Health Checker

## Context

Battery Health Checker (`desktop-app/`, Tauri/Rust Windows power-path and
ACPI diagnostics) was copied to `D:\INSANE-APPS\INSANE-BTY-CHECKER`.
Baseline audit: `cargo check` PASS; source, icons, `ui/`, and manifests all
present; no hardcoded old-location paths in scripts or configs.

## Defects found

1. `desktop-app/dist/BatteryHealthChecker-Updated.exe` could not be trusted:
   `dist/update-log.txt` records "Timed out waiting for the running app to
   close; exe not replaced", and a `BatteryHealthChecker-Updated` process
   was still running from the copied folder, locking the binary.
2. `scripts/build-portable.ps1` packages the release binary as
   `BatteryHealthChecker.exe` inside the portable zip; it never writes the
   `BatteryHealthChecker-Updated.exe` name the user actually runs, so the
   dist binary needs an explicit copy step after a fresh build.
3. No `start.bat` launcher anywhere in the project.

## Requirements

- R1: Close the stale running instance (user-approved) before replacing the
  binary.
- R2: Fresh `cargo build --release`; copy
  `src-tauri\target\release\battery-health-checker.exe` to
  `dist\BatteryHealthChecker-Updated.exe`.
- R3: Run `build-portable.ps1` to regenerate the portable zip + SHA-256
  checksums.
- R4: Launch-smoke the fresh exe. If the app manifest demands elevation and
  no interactive consent is available, mark UNCERTAIN rather than PASS.
- R5: `start.bat` at project root, `%~dp0`-relative, fully quoted.

## Acceptance criteria

Mirrors `.gravitas/opencode-contract.json` for this project.
