import { initBrowserBatteryPreview } from "./browserBattery.js";
import { createDegradationChart } from "./charts.js";
import { formatDuration } from "./metrics.js";
import { loadLatestRelease } from "./releases.js";
import { parseBatteryReport } from "./reportParser.js";

const CIRCUMFERENCE = 2 * Math.PI * 74;

let currentReport = null;
let selectedBatIndex = 0;
let chartController = null;

function initTheme() {
  const saved = localStorage.getItem("bhc-web-theme");
  const prefersDark =
    typeof window !== "undefined" &&
    window.matchMedia &&
    window.matchMedia("(prefers-color-scheme: dark)").matches;
  const initial = saved || (prefersDark ? "dark" : "light");
  applyTheme(initial);

  document.getElementById("theme-toggle")?.addEventListener("click", () => {
    const current = document.documentElement.getAttribute("data-theme");
    const next = current === "dark" ? "light" : "dark";
    applyTheme(next);
    localStorage.setItem("bhc-web-theme", next);
  });
}

function applyTheme(theme) {
  document.documentElement.setAttribute("data-theme", theme);
  const btn = document.getElementById("theme-toggle");
  if (btn) {
    btn.textContent = theme === "dark" ? "☀️ Light" : "🌙 Dark";
    btn.setAttribute("aria-pressed", String(theme === "dark"));
  }
  if (chartController) chartController.redraw();
}

async function initReleases() {
  const { release, source } = await loadLatestRelease();
  document.getElementById("release-tag").textContent = `${release.tagName} · ${release.publishedAt}`;
  document.getElementById("release-source-note").textContent =
    source === "github-api" ? "Live from GitHub Releases" : "Latest release metadata";

  const exeBtn = document.getElementById("btn-download-exe");
  const zipBtn = document.getElementById("btn-download-zip");
  if (exeBtn) {
    exeBtn.href = release.installer.url;
    exeBtn.querySelector(".btn-meta").textContent = `${release.installer.name} (${release.installer.sizeLabel})`;
  }
  if (zipBtn) {
    zipBtn.href = release.portable.url;
    zipBtn.querySelector(".btn-meta").textContent = `${release.portable.name} (${release.portable.sizeLabel})`;
  }

  document.getElementById("sha-installer").textContent = release.installer.sha256;
  document.getElementById("sha-portable").textContent = release.portable.sha256;

  const list = document.getElementById("release-changelog");
  if (list) {
    list.innerHTML = release.changelog.map((item) => `<li>${escapeHtml(item)}</li>`).join("");
  }
}

function setupCommandCopy() {
  const cmdXml = 'powercfg /batteryreport /xml /output "%USERPROFILE%\\Desktop\\batteryreport.xml"';
  const cmdHtml = 'powercfg /batteryreport /output "%USERPROFILE%\\Desktop\\battery-report.html"';
  const cmdBox = document.getElementById("powercfg-command-text");
  let activeMode = "xml";

  document.querySelectorAll("[data-cmd-mode]").forEach((btn) => {
    btn.addEventListener("click", () => {
      activeMode = btn.getAttribute("data-cmd-mode");
      document.querySelectorAll("[data-cmd-mode]").forEach((b) => b.classList.remove("active"));
      btn.classList.add("active");
      if (cmdBox) cmdBox.textContent = activeMode === "xml" ? cmdXml : cmdHtml;
    });
  });

  document.getElementById("btn-copy-cmd")?.addEventListener("click", async () => {
    const text = cmdBox?.textContent || cmdXml;
    const status = document.getElementById("copy-status");
    try {
      await navigator.clipboard.writeText(text);
      if (status) status.textContent = "Copied!";
      setTimeout(() => {
        if (status) status.textContent = "Copy";
      }, 1800);
    } catch {
      if (status) status.textContent = "Select & Ctrl+C";
    }
  });
}

function renderReport(report) {
  currentReport = report;
  selectedBatIndex = 0;

  const emptyEl = document.getElementById("analyzer-placeholder");
  const resultEl = document.getElementById("analyzer-results");
  emptyEl?.classList.add("hidden");
  resultEl?.classList.remove("hidden");

  renderBatteryTabs(report);
  renderSelectedBattery(report);

  chartController.setData(report.history || []);
}

function renderBatteryTabs(report) {
  const wrap = document.getElementById("web-battery-tabs");
  if (!wrap) return;
  if (!report.batteries || report.batteries.length <= 1) {
    wrap.classList.add("hidden");
    return;
  }
  wrap.classList.remove("hidden");
  wrap.innerHTML = "";
  report.batteries.forEach((b, idx) => {
    const btn = document.createElement("button");
    btn.className = `bat-pill ${idx === selectedBatIndex ? "active" : ""}`;
    btn.textContent = b.id || `Battery ${idx + 1}`;
    btn.addEventListener("click", () => {
      selectedBatIndex = idx;
      renderBatteryTabs(report);
      renderSelectedBattery(report);
    });
    wrap.appendChild(btn);
  });
}

function renderSelectedBattery(report) {
  const bat = report.batteries[selectedBatIndex] || report.batteries[0];
  const errBox = document.getElementById("analyzer-error");
  errBox?.classList.add("hidden");

  if (!bat) {
    document.getElementById("web-health-pct").textContent = "—%";
    return;
  }

  const h = bat.health;
  document.getElementById("web-health-pct").textContent =
    h.rawHealthPct != null ? `${h.rawHealthPct.toFixed(1)}%` : "—%";
  document.getElementById("web-wear-pct").textContent =
    h.wearLevelPct != null ? `Wear: ${h.wearLevelPct.toFixed(1)}%` : "Wear: —%";

  const arc = document.getElementById("web-ring-arc");
  const offset = CIRCUMFERENCE * (1 - Math.max(0, Math.min(100, h.visualHealthPct)) / 100);
  arc.setAttribute("stroke-dashoffset", offset.toFixed(2));

  let stroke = "var(--healthy)";
  let badgeClass = "status-pill status-healthy";
  if (h.category === "fair") {
    stroke = "var(--fair)";
    badgeClass = "status-pill status-fair";
  } else if (h.category === "replace_soon") {
    stroke = "var(--poor)";
    badgeClass = "status-pill status-poor";
  }
  arc.style.stroke = stroke;

  const badge = document.getElementById("web-health-badge");
  badge.className = badgeClass;
  badge.textContent = h.statusLabel;

  document.getElementById("web-overprovision-tip").classList.toggle("hidden", !h.overProvisioned);

  const unit = bat.unitLabel || "mWh";
  document.getElementById("web-full-cap").textContent =
    bat.fullChargeCapacity != null ? `${bat.fullChargeCapacity.toLocaleString()} ${unit}` : "—";
  document.getElementById("web-design-cap").textContent =
    bat.designCapacity != null ? `${bat.designCapacity.toLocaleString()} ${unit}` : "—";
  document.getElementById("web-cap-bar").style.width = `${h.visualHealthPct}%`;

  document.getElementById("web-spec-id").textContent = bat.id || "—";
  document.getElementById("web-spec-mfg").textContent = bat.manufacturer || "—";
  document.getElementById("web-spec-chem").textContent = bat.chemistry || "—";
  document.getElementById("web-spec-serial").textContent = bat.serialNumber || "—";
  document.getElementById("web-spec-cycles").textContent = bat.cycleCountDisplay || "Not reported by firmware";
  document.getElementById("web-spec-format").textContent = `${report.sourceFormat.toUpperCase()} (${report.history.length} history pts)`;

  const rt = report.runtimeEstimates;
  document.getElementById("web-rt-full").textContent = rt?.fullChargeActiveSec
    ? `${formatDuration(rt.fullChargeActiveSec)} active / ${formatDuration(rt.fullChargeStandbySec)} standby`
    : "—";
  document.getElementById("web-rt-design").textContent = rt?.designActiveSec
    ? `${formatDuration(rt.designActiveSec)} active / ${formatDuration(rt.designStandbySec)} standby`
    : "—";
}

function showError(msg) {
  const errBox = document.getElementById("analyzer-error");
  if (!errBox) return;
  errBox.textContent = msg;
  errBox.classList.remove("hidden");
}

function handleFile(file) {
  if (!file) return;
  const reader = new FileReader();
  reader.onload = () => {
    try {
      const parsed = parseBatteryReport(file.name, String(reader.result || ""));
      renderReport(parsed);
    } catch (err) {
      showError(err.message || "Could not parse battery report file.");
    }
  };
  reader.readAsText(file);
}

function setupDropZone() {
  const zone = document.getElementById("drop-zone");
  const input = document.getElementById("report-file-input");

  zone?.addEventListener("click", () => input?.click());
  zone?.addEventListener("keydown", (e) => {
    if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      input?.click();
    }
  });

  input?.addEventListener("change", (e) => {
    const file = e.target.files?.[0];
    if (file) handleFile(file);
  });

  zone?.addEventListener("dragover", (e) => {
    e.preventDefault();
    zone.classList.add("drag-active");
  });
  zone?.addEventListener("dragleave", () => zone.classList.remove("drag-active"));
  zone?.addEventListener("drop", (e) => {
    e.preventDefault();
    zone.classList.remove("drag-active");
    const file = e.dataTransfer?.files?.[0];
    if (file) handleFile(file);
  });

  document.getElementById("btn-load-sample")?.addEventListener("click", async () => {
    try {
      const res = await fetch("./samples/mock-batteryreport.xml");
      if (!res.ok) throw new Error("Sample XML fixture could not be loaded.");
      const xml = await res.text();
      const parsed = parseBatteryReport("mock-batteryreport.xml", xml);
      renderReport(parsed);
    } catch (err) {
      showError(err.message);
    }
  });

  document.getElementById("btn-download-json")?.addEventListener("click", () => {
    if (!currentReport) return;
    const blob = new Blob([JSON.stringify(currentReport, null, 2)], { type: "application/json" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = "battery-health-summary.json";
    a.click();
    URL.revokeObjectURL(url);
  });

  document.getElementById("btn-print-pdf")?.addEventListener("click", () => {
    if (!currentReport) return;
    window.print();
  });
}

function escapeHtml(s) {
  return String(s)
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;");
}

document.addEventListener("DOMContentLoaded", () => {
  initTheme();
  chartController = createDegradationChart(
    document.getElementById("web-degradation-chart"),
    document.getElementById("web-chart-tooltip")
  );
  window.addEventListener("resize", () => chartController.redraw());
  setupCommandCopy();
  setupDropZone();
  initReleases();
  initBrowserBatteryPreview();
});
