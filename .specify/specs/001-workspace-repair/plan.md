# Plan 001 — Battery Health Checker

## Approach

No source edits. Sequence matters because the running stale instance locks
the dist binary:

1. Close `BatteryHealthChecker-Updated` (user-approved).
2. `cargo build --release --manifest-path src-tauri\Cargo.toml`.
3. Copy `src-tauri\target\release\battery-health-checker.exe` ->
   `dist\BatteryHealthChecker-Updated.exe` (only after a successful build).
4. Run `scripts\build-portable.ps1` — it reuses the existing target exe and
   regenerates the portable zip + `checksums-sha256.txt`.
5. Launch-smoke the fresh dist exe; `start.bat` at project root.

## Risks and mitigations

- Elevation: the app ships an admin manifest variant for full WMI/powercfg
  diagnostics. If an unattended launch blocks on a UAC prompt, the smoke is
  marked UNCERTAIN (not PASS) in the report.
- Locked file: if the close fails, the copy step fails loudly; diagnose the
  locking process instead of retrying the same copy.
- Rollback: only build artifacts (`target/`, `dist/`) are written; sources,
  UI, and manifests are untouched.

## Validators (fresh, after final edit)

cargo release build, dist exe timestamp/size, portable zip + checksums
regenerated, launch smoke.
