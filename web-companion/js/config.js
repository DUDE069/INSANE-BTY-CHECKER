// Central configuration for the static companion portal.
// Replace GITHUB_REPO with your "username/repo-name" before publishing.
export const GITHUB_REPO = "YOUR_GITHUB_USERNAME/YOUR_REPO";

export const FALLBACK_RELEASE = {
  tagName: "v1.0.0",
  publishedAt: "2026-12-09",
  releaseUrl: `https://github.com/${GITHUB_REPO}/releases`,
  changelog: [
    "Three-Tier Windows Telemetry Engine (Win32 IOCTL + COM WMI + language-independent powercfg XML).",
    "Sub-50 MB idle memory footprint with 15s tray background mode & animation pausing.",
    "Elevation-safe Task Scheduler (/RL HIGHEST) auto-start and --no-admin fallback mode.",
    "Configurable Windows Toast charge/discharge alerts with hysteresis cooldown."
  ],
  installer: {
    name: "Battery Health Checker_1.0.0_x64-setup.exe",
    url: `https://github.com/${GITHUB_REPO}/releases/latest`,
    sizeLabel: "~4.2 MB",
    sha256: "Published with release checksums-sha256.txt"
  },
  portable: {
    name: "Battery-Health-Checker-Portable-win64.zip",
    url: `https://github.com/${GITHUB_REPO}/releases/latest`,
    sizeLabel: "~3.8 MB",
    sha256: "Published with release checksums-sha256.txt"
  }
};
