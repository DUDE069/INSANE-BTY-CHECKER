# Tasks 001 — Battery Health Checker Workspace Copy Repair

- [x] T1 Audit copied tree (baseline `cargo check` PASS; sources/icons/ui complete)
- [x] T2 Write `.gravitas/opencode-contract.json` acceptance criteria + scope
- [ ] T3 Close stale elevated instance (PID 2780) — BLOCKED: `Stop-Process`
  and `taskkill /F` both returned Access denied from the non-elevated shell.
  Manual close required (app window / Task Manager as admin). Not retried
  identically after two denials.
- [x] T4 `cargo build --release` — PASS, exit 0 (9m04s)
- [x] T5 dist exe replaced with fresh binary — PASS by SHA-256:
  target = dist = 465916A7...3D815 (the running instance is not locking the
  dist copy); 3,971,072 bytes, 2026-12-15 22:34
- [x] T6 `build-portable.ps1` regenerated portable zip (1,730,218 bytes) +
  `checksums-sha256.txt`
- [x] T7 Launch smoke of fresh dist exe — PASS (new instance PID 22148
  started and stayed alive; elevated, so it could not be auto-closed either)
- [x] T8 Add root `start.bat` (`%~dp0`-relative, fully quoted)
- [x] T9 SpecKit artifacts: spec.md, plan.md, tasks.md (this file), checklist.md

## Manual steps for the user

1. Close Battery Health Checker windows PID 2780 (stale) and PID 22148
   (fresh smoke instance) via their UI or Task Manager.
2. Relaunch anytime via `INSANE-BTY-CHECKER\start.bat`.
