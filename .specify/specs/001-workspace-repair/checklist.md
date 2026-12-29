# Checklist 001 (Analyze) — Battery Health Checker

## Analysis questions

- [x] Defects evidence-based? Yes — stale-exe evidence from
  `dist/update-log.txt` + live process; copy-name gap read in
  `build-portable.ps1`.
- [x] Scope respected? Writes: `target/`, `dist/` artifacts, `start.bat`,
  `.gravitas/`, `.specify/specs/`. No source edits.
- [x] Preservation? Rust sources, UI, manifests untouched.
- [x] Fresh evidence after final edit? Yes — release build, SHA-256 match
  (target vs dist), regenerated zip/checksums, launch smoke (new PID).
- [ ] Stale-instance close criterion? NOT met from this shell: PID 2780 is
  elevated; two distinct kill mechanisms returned Access denied. Marked
  UNCERTAIN/manual instead of fabricating a pass. Binary replacement was
  nevertheless proven by hash equality.

## Residual risks

- Two elevated instances (2780 stale, 22148 fresh smoke) remain until the
  user closes them. Fresh dist binary is verified regardless.
- Elevation-on-launch is by design (admin manifest for WMI/powercfg);
  `--no-admin` fallback documented in the portable README.

## Verdict

VERDICT: FAIL -- stale elevated instance PID 2780 could not be closed from the non-elevated repair shell (Access denied, two mechanisms); all other criteria PASS with fresh evidence (release build, SHA-256-verified dist exe, zip+checksums, launch smoke).
