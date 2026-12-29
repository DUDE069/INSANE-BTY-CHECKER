(function () {
  const invoke = window.__TAURI__?.core?.invoke;
  const listen = window.__TAURI__?.event?.listen;

  const CIRCUMFERENCE = 2 * Math.PI * 74; // r = 74
  const liveSamples = [];
  let selectedBatteryIndex = -1; // -1 = aggregate
  let latestSnapshot = null;
  let latestHistorical = null;
  let latestHistoryRevision = 0;
  let isPaused = false;
  let diagnosticsSignature = "";

  const ICONS = {
    bolt: '<svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M13.5 2 4 14h6l-1.5 8L19 10h-6l.5-8z"/></svg>',
    plug:
      '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M9 2v6M15 2v6"/><path d="M6 8h12v3a6 6 0 0 1-6 6 6 6 0 0 1-6-6V8z"/><path d="M12 17v5"/></svg>',
    battery:
      '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="2" y="7" width="17" height="10" rx="2"/><path d="M21 10v4"/><rect x="4.5" y="9.5" width="7" height="5" rx="1" fill="currentColor" stroke="none"/></svg>',
    pause:
      '<svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><rect x="7" y="5" width="3.5" height="14" rx="1.2"/><rect x="13.5" y="5" width="3.5" height="14" rx="1.2"/></svg>',
    clock:
      '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/></svg>',
  };

  const PATH_META = {
    no_battery: {
      label: "No Battery",
      cls: "path-unknown",
      node: "idle",
      icon: "plug",
      strip: "is-unknown",
      verdict: "No battery detected",
      detail: "This PC is running on AC power only.",
    },
    transitioning: {
      label: "Stabilizing",
      cls: "path-transition",
      node: "idle",
      icon: "clock",
      strip: "is-transition",
      verdict: "Checking your battery status…",
      detail: "Waiting for the power readings to settle.",
    },
    ac_bypass_limit_hold: {
      label: "AC Bypass",
      cls: "path-bypass",
      node: "bypass",
      icon: "plug",
      strip: "is-bypass",
      verdict: "Bypass charging — your battery is at its charge limit",
      detail: "AC is powering the PC directly; the battery is held at its charge limit.",
    },
    ac_bypass_full: {
      label: "AC Bypass · Full",
      cls: "path-bypass",
      node: "bypass",
      icon: "plug",
      strip: "is-bypass",
      verdict: "Bypass charging — your battery is full",
      detail: "AC powers the PC directly; the battery is neither charging nor discharging.",
    },
    ac_hybrid_drain: {
      label: "Hybrid Drain",
      cls: "path-hybrid",
      node: "hybrid",
      icon: "bolt",
      strip: "is-hybrid",
      verdict: "Hybrid mode — AC and battery are both active",
      detail: "AC is connected, but the battery is still helping power the PC.",
    },
    ac_trickle_top_off: {
      label: "Top-Off",
      cls: "path-trickle",
      node: "trickle",
      icon: "bolt",
      strip: "is-trickle",
      verdict: "Your battery is trickle charging",
      detail: "AC is slowly topping the battery off.",
    },
    ac_charging: {
      label: "Charging",
      cls: "path-charging",
      node: "charging",
      icon: "bolt",
      strip: "is-charging",
      verdict: "Your battery is charging",
      detail: "AC is connected and delivering charge to the battery.",
    },
    battery_discharging: {
      label: "On Battery",
      cls: "path-discharging",
      node: "discharging",
      icon: "battery",
      strip: "is-discharging",
      verdict: "Your battery is discharging",
      detail: "The battery is powering the PC — AC is not connected.",
    },
    battery_idle_unknown: {
      label: "Idle",
      cls: "path-unknown",
      node: "idle",
      icon: "pause",
      strip: "is-idle",
      verdict: "Your battery is idle",
      detail: "No measurable charge or discharge current.",
    },
  };

  const SOURCE_LABEL = {
    hardware_ioctl: "IOCTL_BATTERY_QUERY_STATUS",
    nt_power_api: "CallNtPowerInformation",
    wmi_fallback: "WMI BatteryStatus",
    delta_capacity_estimate: "ΔCapacity estimate (30 s)",
    unavailable: "Unavailable",
  };

  const NODE_SUB = {
    bypass: "isolated",
    charging: "charging",
    trickle: "top-off",
    discharging: "draining",
    hybrid: "assisting",
    idle: "—",
  };

  function escapeHtml(value) {
    return String(value ?? "")
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  }

  /** Never render "+0.0 W": values inside the bypass deadband read as 0.00 W. */
  function formatWatts(watts) {
    if (typeof watts !== "number" || !Number.isFinite(watts)) return "— W";
    if (Math.round(watts * 100) === 0) return "0.00 W";
    return `${watts > 0 ? "+" : ""}${watts.toFixed(1)} W`;
  }

  function formatStateDuration(seconds) {
    if (typeof seconds !== "number" || !Number.isFinite(seconds) || seconds < 0) return "—";
    if (seconds < 60) return `${seconds.toFixed(1)} s`;
    const mins = Math.floor(seconds / 60);
    const secs = Math.round(seconds % 60);
    return `${mins} m ${secs} s`;
  }

  function applyHistorical(payload) {
    const report = payload?.report ?? payload;
    if (!report) return;
    latestHistorical = report;
    if (typeof report.revision === "number") {
      latestHistoryRevision = report.revision;
    }
    if (latestSnapshot) {
      latestSnapshot = { ...latestSnapshot, historical: report };
    }
    renderHistorical(report);
  }

  function setPauseState(paused) {
    isPaused = paused;
    document.body.classList.toggle("paused-animations", paused);
    if (!paused && latestSnapshot) {
      renderSnapshot(latestSnapshot);
    }
  }

  document.addEventListener("visibilitychange", () => {
    setPauseState(document.hidden);
  });

  function applyTheme(theme) {
    document.documentElement.setAttribute("data-theme", theme || "system");
  }

  function setupTabs() {
    window.BtyConsoleLog?.info("ui", "setupTabs initialized");
    document.querySelectorAll(".tab-btn").forEach((btn) => {
      btn.addEventListener("click", () => {
        const target = btn.getAttribute("data-tab");
        window.BtyConsoleLog?.info("ui", `Tab switched -> ${target}`);
        document.querySelectorAll(".tab-btn").forEach((b) => b.classList.remove("active"));
        document.querySelectorAll(".tab-panel").forEach((p) => p.classList.remove("active"));
        btn.classList.add("active");
        document.getElementById(`tab-${target}`)?.classList.add("active");
        const historical = latestHistorical || latestSnapshot?.historical;
        if (target === "history" && historical) {
          window.DesktopCharts.drawHistoryChart(
            document.getElementById("history-chart"),
            historical.capacity_history
          );
        }
        if (target === "console") {
          renderConsoleEntries(true);
        }
      });
    });
  }

  let consoleFilterLevel = "all";
  let consoleSearchText = "";
  let consoleRenderQueued = false;

  function updateConsoleBadge() {
    const badge = document.getElementById("console-err-badge");
    const counts = window.BtyConsoleLog?.getCounts() || { error: 0 };
    if (!badge) return;
    if (counts.error > 0) {
      badge.textContent = counts.error > 99 ? "99+" : String(counts.error);
      badge.classList.remove("hidden");
    } else {
      badge.textContent = "0";
      badge.classList.add("hidden");
    }
  }

  function getFilteredConsoleEntries() {
    const all = window.BtyConsoleLog?.getEntries() || [];
    const q = consoleSearchText.trim().toLowerCase();
    return all.filter((entry) => {
      if (consoleFilterLevel === "error" && entry.level !== "error") return false;
      if (consoleFilterLevel === "warn" && entry.level !== "warn") return false;
      if (q) {
        const hay = `${entry.source} ${entry.message} ${entry.level}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
  }

  function renderConsoleEntries(force = false) {
    updateConsoleBadge();
    const tab = document.getElementById("tab-console");
    if (!force && (!tab || !tab.classList.contains("active"))) return;

    const stream = document.getElementById("console-stream");
    const stats = document.getElementById("console-stats");
    const autoScrollEl = document.getElementById("console-autoscroll");
    if (!stream) return;

    const filtered = getFilteredConsoleEntries();
    if (stats) {
      const counts = window.BtyConsoleLog?.getCounts() || { total: 0, error: 0, warn: 0 };
      stats.textContent = `${filtered.length}/${counts.total} entries · ${counts.error} err · ${counts.warn} warn`;
    }

    if (filtered.length === 0) {
      stream.innerHTML = '<div class="console-entry"><span class="console-msg">No matching log entries.</span></div>';
      return;
    }

    stream.innerHTML = filtered
      .map((e) => {
        const timeText = e.relMs != null ? `${e.timestamp} (+${e.relMs}ms)` : e.timestamp;
        return `<div class="console-entry level-${escapeHtml(e.level)}">
          <span class="console-time">${escapeHtml(timeText)}</span>
          <span class="console-lvl">${escapeHtml(e.level)}</span>
          <span class="console-src">[${escapeHtml(e.source)}]</span>
          <span class="console-msg">${escapeHtml(e.message)}</span>
        </div>`;
      })
      .join("");

    if (!autoScrollEl || autoScrollEl.checked) {
      stream.scrollTop = stream.scrollHeight;
    }
  }

  function setupConsoleTab() {
    document.querySelectorAll("[data-console-level]").forEach((btn) => {
      btn.addEventListener("click", () => {
        document.querySelectorAll("[data-console-level]").forEach((b) => b.classList.remove("active"));
        btn.classList.add("active");
        consoleFilterLevel = btn.getAttribute("data-console-level") || "all";
        renderConsoleEntries(true);
      });
    });

    document.getElementById("console-search")?.addEventListener("input", (e) => {
      consoleSearchText = e.target.value || "";
      renderConsoleEntries(true);
    });

    document.getElementById("btn-console-copy")?.addEventListener("click", async () => {
      const text = window.BtyConsoleLog?.formatAll(getFilteredConsoleEntries()) || "";
      try {
        if (navigator.clipboard?.writeText) {
          await navigator.clipboard.writeText(text);
        } else {
          const ta = document.createElement("textarea");
          ta.value = text;
          document.body.appendChild(ta);
          ta.select();
          document.execCommand("copy");
          document.body.removeChild(ta);
        }
        window.BtyConsoleLog?.info("console", `Copied ${getFilteredConsoleEntries().length} log entries`);
      } catch (err) {
        window.BtyConsoleLog?.error("console", `Copy failed: ${err}`);
      }
    });

    document.getElementById("btn-console-clear")?.addEventListener("click", async () => {
      window.BtyConsoleLog?.clear();
      if (invoke) {
        try {
          await invoke("clear_backend_logs");
        } catch (err) {
          window.BtyConsoleLog?.warn("console", `clear_backend_logs failed: ${err}`);
        }
      }
      renderConsoleEntries(true);
    });

    window.BtyConsoleLog?.subscribe(() => {
      if (consoleRenderQueued) return;
      consoleRenderQueued = true;
      requestAnimationFrame(() => {
        consoleRenderQueued = false;
        renderConsoleEntries(false);
      });
    });
    updateConsoleBadge();
  }

  function renderNotices(notices) {
    const stack = document.getElementById("notices-container");
    if (!stack) return;
    stack.innerHTML = "";
    (notices || []).forEach((n) => {
      const div = document.createElement("div");
      div.className = `notice-banner notice-${n.severity || "info"}`;
      div.textContent = `[${n.code}] ${n.message}`;
      stack.appendChild(div);
    });
  }

  function pushTransientNotice(code, message, severity = "info") {
    renderNotices([
      ...(latestSnapshot?.notices || []),
      { severity, code, message },
    ]);
  }

  function renderBatterySelector(snapshot) {
    const bar = document.getElementById("multi-battery-bar");
    const container = document.getElementById("battery-selector-pills");
    if (!bar || !container) return;

    if (!snapshot.batteries || snapshot.batteries.length <= 1) {
      bar.classList.add("hidden");
      selectedBatteryIndex = snapshot.batteries?.length === 1 ? snapshot.batteries[0].index : -1;
      return;
    }

    bar.classList.remove("hidden");
    container.innerHTML = "";

    const makePill = (label, idx) => {
      const btn = document.createElement("button");
      btn.className = `bat-pill ${selectedBatteryIndex === idx ? "active" : ""}`;
      btn.textContent = label;
      btn.addEventListener("click", () => {
        selectedBatteryIndex = idx;
        renderSnapshot(latestSnapshot);
      });
      return btn;
    };

    container.appendChild(makePill(`All Batteries (${snapshot.batteries.length})`, -1));
    snapshot.batteries.forEach((b) => {
      container.appendChild(makePill(b.id || `Battery ${b.index + 1}`, b.index));
    });
  }

  function renderHealthRing(health) {
    const arc = document.getElementById("health-ring-arc");
    const pctEl = document.getElementById("health-pct-value");
    const wearEl = document.getElementById("wear-pct-value");
    const pill = document.getElementById("health-status-pill");
    const tip = document.getElementById("overprovision-note");

    const rawPct = health?.raw_health_pct;
    const visPct = health?.visual_health_pct ?? 0;

    pctEl.textContent = typeof rawPct === "number" ? `${rawPct.toFixed(1)}%` : "—%";
    wearEl.textContent =
      typeof health?.wear_level_pct === "number"
        ? `Wear: ${health.wear_level_pct.toFixed(1)}%`
        : "Wear: —%";

    const offset = CIRCUMFERENCE * (1 - Math.max(0, Math.min(100, visPct)) / 100);
    arc.setAttribute("stroke-dashoffset", offset.toFixed(2));

    let color = "var(--text-muted)";
    let pillClass = "status-pill";
    if (health?.category === "healthy") {
      color = "var(--healthy)";
      pillClass = "status-pill status-healthy";
    } else if (health?.category === "fair") {
      color = "var(--fair)";
      pillClass = "status-pill status-fair";
    } else if (health?.category === "replace_soon") {
      color = "var(--poor)";
      pillClass = "status-pill status-poor";
    }
    arc.style.stroke = color;
    pill.className = pillClass;
    pill.textContent = health?.status_label || "Unknown";

    tip.classList.toggle("hidden", !health?.over_provisioned);

    document
      .getElementById("static-fcc-note")
      ?.classList.toggle("hidden", !health?.static_fcc_suspected);
    document
      .getElementById("ec-fade-note")
      ?.classList.toggle("hidden", !health?.ec_reports_no_fade);
  }

  function svgClass(id, className) {
    const el = document.getElementById(id);
    if (el) el.setAttribute("class", className);
  }

  function setMarker(link, { active, reverse }) {
    if (!link) return;
    link.removeAttribute("marker-end");
    link.removeAttribute("marker-start");
    if (!active) return;
    if (reverse) {
      link.setAttribute("marker-start", "url(#flow-arrow)");
    } else {
      link.setAttribute("marker-end", "url(#flow-arrow)");
    }
  }

  function renderChargeStatus(path) {
    const strip = document.getElementById("charge-status");
    if (!strip) return;

    const meta = PATH_META[path.state] || PATH_META.battery_idle_unknown;
    strip.className = `charge-status ${meta.strip}`;
    document.getElementById("charge-status-icon").innerHTML =
      ICONS[meta.icon] || ICONS.clock;
    document.getElementById("charge-status-text").textContent =
      path.plain_status || meta.verdict;
    document.getElementById("charge-status-detail").textContent = meta.detail;

    const rateEl = document.getElementById("charge-status-rate");
    rateEl.textContent = formatWatts(path.smoothed_rate_w);
    rateEl.title =
      path.rate_source && path.rate_source !== "unavailable"
        ? `Measured by ${SOURCE_LABEL[path.rate_source] || path.rate_source}`
        : "Rate not reported by any telemetry tier";
  }

  function renderPowerPath(snapshot) {
    const path = snapshot.power_path;
    if (!path) return;

    renderChargeStatus(path);

    const meta = PATH_META[path.state] || PATH_META.battery_idle_unknown;
    const pill = document.getElementById("power-path-pill");
    pill.className = `path-pill ${meta.cls}`;
    pill.textContent = meta.label;

    document.getElementById("power-path-headline").textContent = path.headline || meta.label;
    document.getElementById("power-path-sublabel").textContent = path.sublabel || "";
    document.getElementById("power-path-watts").textContent = formatWatts(path.smoothed_rate_w);
    document.getElementById("power-path-source").textContent =
      SOURCE_LABEL[path.rate_source] || "Unavailable";
    document.getElementById("power-path-duration").textContent = formatStateDuration(
      path.state_duration_sec
    );
    const confidence = path.confidence || "low";
    document.getElementById("power-path-confidence").textContent =
      confidence.charAt(0).toUpperCase() + confidence.slice(1);

    // --- 3-node flow diagram -------------------------------------------------
    const acOnline = path.ac_online === true;
    const mode = meta.node;
    const bypass = mode === "bypass";

    svgClass("flow-ac", `flow-node ${acOnline ? "is-ac" : ""}`.trim());
    svgClass("flow-board", `flow-node ${mode !== "idle" ? `is-${mode}` : ""}`.trim());
    svgClass("flow-battery", `flow-node ${mode !== "idle" ? `is-${mode}` : ""}`.trim());

    const acLink = document.getElementById("flow-ac-link");
    const batteryLink = document.getElementById("flow-battery-link");

    const acFlowing = acOnline && path.state !== "no_battery" && mode !== "discharging";
    acLink?.setAttribute("class", `flow-link ${acFlowing ? "is-ac" : ""}`.trim());
    setMarker(acLink, { active: acFlowing, reverse: false });

    let batteryFlowing = false;
    let reverse = false;
    let batteryClass = "";
    if (mode === "charging" || mode === "trickle") {
      batteryFlowing = true;
      batteryClass = `is-${mode}`;
    } else if (mode === "discharging" || mode === "hybrid") {
      batteryFlowing = true;
      reverse = true;
      batteryClass = `is-${mode}`;
    }
    batteryLink?.setAttribute("class", `flow-link ${batteryClass}`.trim());
    setMarker(batteryLink, { active: batteryFlowing, reverse });

    const acSub = document.getElementById("flow-ac-sub");
    if (acSub) acSub.textContent = acOnline ? "connected" : "unplugged";
    const batterySub = document.getElementById("flow-battery-sub");
    if (batterySub) batterySub.textContent = NODE_SUB[mode] || "—";

    document
      .getElementById("power-path-isolation")
      ?.classList.toggle("hidden", !bypass);
  }

  function renderSensorDrawer(snapshot) {
    const tiers = snapshot.tier_status || {};
    document.getElementById("tier1-chip").textContent =
      `Tier 1 IOCTL: ${tiers.tier1_ioctl || "—"}`;
    document.getElementById("tier15-chip").textContent =
      `Tier 1.5 NtPower: ${tiers.tier1_ntpower || "—"}`;
    document.getElementById("tier2-chip").textContent =
      `Tier 2 WMI: ${tiers.tier2_wmi || "—"}`;
    document.getElementById("tier3-chip").textContent =
      `Tier 3 powercfg: ${tiers.tier3_powercfg || "—"}`;

    const path = snapshot.power_path || {};
    const flags = path.raw_flags;
    const rawEl = document.getElementById("raw-flags");
    if (rawEl && flags) {
      const yesNo = (value) => (value ? "yes" : "no");
      rawEl.textContent =
        `Raw ACPI flags — AC ${flags.power_online ? "online" : "offline"} · ` +
        `charging ${yesNo(flags.charging)} · discharging ${yesNo(flags.discharging)} · ` +
        `critical ${yesNo(flags.critical)} · rate source ` +
        `${SOURCE_LABEL[path.rate_source] || "Unavailable"}`;
    }

    const list = document.getElementById("diagnostics-list");
    const drawer = document.getElementById("telemetry-drawer");
    const diagnostics = snapshot.diagnostics || [];
    const signature = `${diagnostics.length}:${diagnostics[diagnostics.length - 1]?.timestamp || ""}`;
    const shouldRender = drawer?.open || signature !== diagnosticsSignature;
    if (!list || !shouldRender) return;
    diagnosticsSignature = signature;

    if (diagnostics.length === 0) {
      list.innerHTML = `<p class="muted">No hardware-layer failures recorded.</p>`;
      return;
    }

    list.innerHTML = diagnostics
      .slice()
      .reverse()
      .map((entry) => {
        const when = (entry.timestamp || "").replace("T", " ").slice(0, 19);
        const code =
          entry.win32_error_code != null
            ? `<span class="diag-code">win32=0x${Number(entry.win32_error_code)
                .toString(16)
                .toUpperCase()
                .padStart(8, "0")}</span>`
            : "";
        return `<div class="diag-row">
          <span class="diag-time">${escapeHtml(when)}</span>
          <span class="diag-tier">${escapeHtml(entry.tier)}</span>
          ${code}
          <span class="diag-msg">${escapeHtml(entry.message)}</span>
        </div>`;
      })
      .join("");
  }

  function renderHistorical(historical) {
    if (!historical) return;
    const subtitle = document.getElementById("history-subtitle");
    if (historical.status?.status === "dps_disabled") {
      subtitle.textContent =
        "Error 0x422: Diagnostic Policy Service (DPS) is disabled. Enable DPS in services.msc and click Refresh Report.";
    } else if (historical.status?.status === "access_denied") {
      subtitle.textContent =
        "powercfg was denied access. Run the app as Administrator or click Refresh Report.";
    } else if (historical.status?.status === "unavailable") {
      subtitle.textContent = `Historical report unavailable: ${
        historical.status.message || "unknown error"
      }`;
    } else if (historical.generated_at) {
      subtitle.textContent = `Report generated ${historical.generated_at} (${
        historical.capacity_history?.length || 0
      } history records · revision ${historical.revision ?? 0})`;
    }

    window.DesktopCharts.drawHistoryChart(
      document.getElementById("history-chart"),
      historical.capacity_history || []
    );

    const rtBox = document.getElementById("runtime-estimates-box");
    const rt = historical.runtime_estimates;
    if (rtBox) {
      if (rt) {
        const fmt = window.DesktopExporter.formatDuration;
        rtBox.innerHTML = `
          <div class="runtime-box">
            <h3>At Full Charge (${rt.full_charge_capacity ?? "—"} mWh)</h3>
            <p>Active Use: <strong>${fmt(rt.full_charge_active_sec)}</strong></p>
            <p>Connected Standby: <strong>${fmt(rt.full_charge_standby_sec)}</strong></p>
          </div>
          <div class="runtime-box">
            <h3>At Original Design (${rt.design_capacity ?? "—"} mWh)</h3>
            <p>Active Use: <strong>${fmt(rt.design_active_sec)}</strong></p>
            <p>Connected Standby: <strong>${fmt(rt.design_standby_sec)}</strong></p>
          </div>`;
      } else {
        rtBox.innerHTML = `<p class="muted">Runtime estimates not present in powercfg report.</p>`;
      }
    }

    const tbody = document.getElementById("drain-sessions-body");
    if (tbody) {
      const sessions = (historical.recent_sessions || []).slice().reverse().slice(0, 20);
      if (sessions.length === 0) {
        tbody.innerHTML = `<tr><td colspan="4" class="muted">No drain sessions found.</td></tr>`;
      } else {
        tbody.innerHTML = sessions
          .map(
            (s) => `<tr>
              <td>${escapeHtml((s.start_timestamp || "").replace("T", " ").slice(0, 16))}</td>
              <td>${escapeHtml(s.entry_type || "Active")}</td>
              <td>${s.discharge_mwh != null ? `${s.discharge_mwh} mWh` : "—"}</td>
              <td>${s.drain_rate_w != null ? `${s.drain_rate_w.toFixed(1)} W` : "—"}</td>
            </tr>`
          )
          .join("");
      }
    }
  }

  function renderSnapshot(snapshot) {
    if (!snapshot) return;
    // Live payloads intentionally omit `historical`; keep the last fetched report.
    latestSnapshot = { ...snapshot, historical: snapshot.historical ?? latestHistorical };

    document.getElementById("privilege-badge").textContent =
      snapshot.privilege?.mode_label || "Windows Telemetry";

    renderNotices(snapshot.notices);
    renderPowerPath(snapshot);
    renderSensorDrawer(snapshot);

    const noBatView = document.getElementById("no-battery-view");
    const overviewMain = document.getElementById("tab-overview");
    if (!snapshot.aggregate?.has_battery) {
      noBatView.classList.remove("hidden");
      overviewMain.classList.add("hidden");
      document.getElementById("no-bat-ac").textContent = snapshot.aggregate?.ac_online
        ? "AC Online"
        : "Unknown";
      return;
    }

    noBatView.classList.add("hidden");
    if (document.querySelector(".tab-btn.active")?.dataset.tab === "overview") {
      overviewMain.classList.remove("hidden");
    }

    renderBatterySelector(snapshot);

    const unit =
      selectedBatteryIndex >= 0
        ? snapshot.batteries.find((b) => b.index === selectedBatteryIndex) || null
        : null;

    const agg = snapshot.aggregate;
    const health = unit ? unit.health : agg.health;
    const unitLabel = unit ? unit.unit_label : agg.unit_label;
    const fullCap = unit ? unit.full_charged_capacity : agg.total_full_charged_capacity;
    const designCap = unit ? unit.designed_capacity : agg.total_designed_capacity;
    const remCap = unit ? unit.remaining_capacity : agg.total_remaining_capacity;
    const chargePct = unit ? unit.charge_percent : agg.charge_percent;
    const powerW = unit ? unit.power_w : agg.total_power_w;
    const voltageV = unit ? unit.voltage_v : agg.avg_voltage_v;
    const etaSec = unit ? unit.smoothed_eta_seconds : agg.smoothed_eta_seconds;
    const stateLbl = unit ? unit.power_state_label : agg.power_state_label;

    renderHealthRing(health);

    document.getElementById("cap-full-val").textContent =
      fullCap != null ? `${fullCap.toLocaleString()} ${unitLabel}` : "—";
    document.getElementById("cap-design-val").textContent =
      designCap != null ? `${designCap.toLocaleString()} ${unitLabel}` : "—";

    const barPct = health?.visual_health_pct ?? 0;
    document.getElementById("cap-ratio-bar").style.width = `${barPct}%`;

    document.getElementById("power-state-badge").textContent = stateLbl;
    document.getElementById("kpi-charge").textContent =
      chargePct != null ? `${chargePct.toFixed(1)}%` : "—%";
    document.getElementById("kpi-eta").textContent =
      `Smoothed ETA: ${window.DesktopExporter.formatDuration(etaSec)}`;

    document.getElementById("kpi-power").textContent = formatWatts(powerW);
    document.getElementById("kpi-remaining").textContent =
      remCap != null ? `Remaining: ${remCap.toLocaleString()} ${unitLabel}` : "Remaining: —";

    document.getElementById("kpi-voltage").textContent =
      voltageV != null ? `${voltageV.toFixed(2)} V` : "— V";
    const firstUnit = unit || snapshot.batteries[0];
    document.getElementById("kpi-temp").textContent =
      `Temp: ${firstUnit?.temperature_display || "Not reported by firmware"}`;

    document.getElementById("kpi-cycles").textContent =
      firstUnit?.cycle_count_display || "Not reported by firmware";
    document.getElementById("kpi-saver").textContent = `Battery Saver: ${
      agg.battery_saver ? "Active" : "Off"
    }`;

    document.getElementById("spec-device").textContent = firstUnit?.device_name || "—";
    document.getElementById("spec-mfg").textContent = firstUnit?.manufacturer || "—";
    document.getElementById("spec-chem").textContent = firstUnit?.chemistry || "—";
    document.getElementById("spec-serial").textContent = firstUnit?.serial_number || "—";

    // Push sample to rolling chart
    liveSamples.push({
      ts: Date.now(),
      powerW: agg.total_power_w,
      voltageV: agg.avg_voltage_v,
    });
    if (liveSamples.length > 60) liveSamples.shift();

    if (!isPaused) {
      window.DesktopCharts.drawLiveTelemetry(
        document.getElementById("live-chart"),
        liveSamples
      );
    }
  }

  async function initSettings() {
    if (!invoke) return;
    const cfg = await invoke("get_config");
    applyTheme(cfg.theme);

    document.getElementById("cfg-theme").value = cfg.theme || "system";
    document.getElementById("cfg-minimize-tray").checked = !!cfg.minimize_to_tray;
    document.getElementById("cfg-autostart").checked = !!cfg.start_with_windows;
    document.getElementById("cfg-high-enabled").checked = !!cfg.alerts?.high_enabled;
    document.getElementById("cfg-high-threshold").value = cfg.alerts?.high_threshold ?? 80;
    document.getElementById("cfg-low-enabled").checked = !!cfg.alerts?.low_enabled;
    document.getElementById("cfg-low-threshold").value = cfg.alerts?.low_threshold ?? 20;

    document.getElementById("cfg-theme").addEventListener("change", (e) => {
      applyTheme(e.target.value);
    });

    document.getElementById("cfg-autostart").addEventListener("change", async (e) => {
      const fb = document.getElementById("settings-feedback");
      try {
        const res = await invoke("set_windows_autostart", { enabled: e.target.checked });
        fb.textContent = `${res.mechanism}: ${res.message}`;
      } catch (err) {
        fb.textContent = `Auto-start error: ${err}`;
        e.target.checked = !e.target.checked;
      }
    });

    document.getElementById("btn-save-settings").addEventListener("click", async () => {
      const fb = document.getElementById("settings-feedback");
      const current = await invoke("get_config");
      const updated = {
        ...current,
        theme: document.getElementById("cfg-theme").value,
        minimize_to_tray: document.getElementById("cfg-minimize-tray").checked,
        start_with_windows: document.getElementById("cfg-autostart").checked,
        alerts: {
          ...current.alerts,
          high_enabled: document.getElementById("cfg-high-enabled").checked,
          high_threshold: Number(document.getElementById("cfg-high-threshold").value) || 80,
          low_enabled: document.getElementById("cfg-low-enabled").checked,
          low_threshold: Number(document.getElementById("cfg-low-threshold").value) || 20,
        },
      };
      try {
        await invoke("save_config", { newConfig: updated });
        applyTheme(updated.theme);
        fb.textContent = "Preferences saved to %APPDATA%\\BatteryHealthChecker\\config.json";
      } catch (err) {
        fb.textContent = `Failed to save settings: ${err}`;
      }
    });

    document.getElementById("btn-test-toast").addEventListener("click", async () => {
      await invoke("send_test_alert");
      document.getElementById("settings-feedback").textContent = "Test Windows toast dispatched.";
    });
  }

  function setupActions() {
    window.BtyConsoleLog?.info("ui", "setupActions initialized");
    if (!invoke) return;

    const refreshBtn = document.getElementById("btn-refresh-report");
    refreshBtn?.addEventListener("click", async () => {
      if (refreshBtn.disabled) return;
      window.BtyConsoleLog?.info("ui", "Action: Refresh Report clicked");
      refreshBtn.disabled = true;
      const original = refreshBtn.textContent;
      refreshBtn.textContent = "Refreshing…";
      try {
        // Fire-and-forget: results arrive as battery-history / battery-live events.
        await invoke("refresh_all");
      } catch (err) {
        pushTransientNotice("REFRESH_FAILED", `Refresh failed: ${err}`, "error");
      } finally {
        setTimeout(() => {
          refreshBtn.disabled = false;
          refreshBtn.textContent = original;
        }, 2000);
      }
    });

    document.getElementById("btn-hide-tray")?.addEventListener("click", async () => {
      window.BtyConsoleLog?.info("ui", "Action: Hide to Tray clicked");
      await invoke("hide_to_tray");
    });

    document.querySelectorAll("[data-export]").forEach((btn) => {
      btn.addEventListener("click", async () => {
        const format = btn.getAttribute("data-export");
        window.BtyConsoleLog?.info("ui", `Action: Export ${format} clicked`);
        try {
          const savedPath = await invoke("export_report", { format });
          pushTransientNotice(
            "EXPORT_SAVED",
            `Exported ${format.toUpperCase()} report to: ${savedPath}`
          );
        } catch (err) {
          window.BtyConsoleLog?.error("ui", `Export failed (${format}): ${err}`);
          alert(`Export failed: ${err}`);
        }
      });
    });
  }

  async function bootstrap() {
    setupTabs();
    setupConsoleTab();
    window.DesktopExporter.setupModals();
    setupActions();
    await initSettings();

    if (listen) {
      await listen("bty-log", (event) => {
        window.BtyConsoleLog?.ingestBackendEntry(event.payload);
      });
      // Live telemetry (no history array) and history (revisioned) are fully
      // decoupled: a 1.5 s tick never re-serializes the powercfg report.
      await listen("battery-live", (event) => {
        if (isPaused) {
          latestSnapshot = event.payload;
          return;
        }
        renderSnapshot(event.payload);
      });
      await listen("battery-history", (event) => {
        const { revision, report } = event.payload || {};
        if (typeof revision === "number" && revision <= latestHistoryRevision) return;
        applyHistorical(report);
      });
      await listen("app-visibility", (event) => {
        setPauseState(!event.payload);
      });
    }

    if (invoke) {
      try {
        const backendLogs = await invoke("get_backend_logs");
        window.BtyConsoleLog?.ingestBackendBatch(backendLogs);
      } catch (err) {
        console.warn("Initial backend logs unavailable:", err);
      }

      try {
        // Single shared startup projection: the poller has already collected it,
        // so the frontend never triggers a duplicate hardware probe.
        const cached = await invoke("get_cached_state");
        renderSnapshot(cached.live);
        latestHistoryRevision = cached.history_revision || 0;

        if (latestHistoryRevision > 0) {
          // Cache hit inside the 30-minute TTL: instant, no powercfg run.
          const report = await invoke("get_historical_report", { forceRefresh: false });
          applyHistorical(report);
        }
      } catch (err) {
        console.warn("Initial state unavailable:", err);
      }
    }

    window.addEventListener("resize", () => {
      if (!isPaused && latestSnapshot) {
        window.DesktopCharts.drawLiveTelemetry(
          document.getElementById("live-chart"),
          liveSamples
        );
        const historical = latestHistorical || latestSnapshot.historical;
        if (historical) {
          window.DesktopCharts.drawHistoryChart(
            document.getElementById("history-chart"),
            historical.capacity_history || []
          );
        }
      }
    });
  }

  bootstrap();
})();
