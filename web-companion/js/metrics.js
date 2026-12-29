/**
 * Shared metric formulas and formatting helpers aligned with /docs/METRICS_AND_FORMULAS.md.
 */

export function computeHealthMetrics(designCapacity, fullChargeCapacity) {
  if (!Number.isFinite(designCapacity) || !Number.isFinite(fullChargeCapacity) || designCapacity <= 0) {
    return {
      rawHealthPct: null,
      visualHealthPct: 0,
      wearLevelPct: null,
      overProvisioned: false,
      category: "unknown",
      statusLabel: "Unknown",
    };
  }

  const raw = (fullChargeCapacity / designCapacity) * 100;
  const rawHealthPct = Math.round(raw * 10) / 10;
  const visualHealthPct = Math.round(Math.max(0, Math.min(100, raw)) * 10) / 10;
  const wearLevelPct = Math.round(Math.max(0, 100 - raw) * 10) / 10;
  const overProvisioned = raw > 100;

  let category = "replace_soon";
  let statusLabel = "Replace Soon";
  if (raw >= 80) {
    category = "healthy";
    statusLabel = "Healthy";
  } else if (raw >= 60) {
    category = "fair";
    statusLabel = "Fair";
  }

  return {
    rawHealthPct,
    visualHealthPct,
    wearLevelPct,
    overProvisioned,
    category,
    statusLabel,
  };
}

/**
 * Parses numeric capacity strings from Windows XML or localized HTML reports
 * e.g. "69,993 mWh", "69 993 mWh", "69.993 mWh", "69993".
 */
export function parseNumericCapacity(raw) {
  if (raw == null) return null;
  const str = String(raw).trim();
  if (!str || str === "-" || str === "—") return null;

  // Strip units like mWh, mAh, %, whitespace, NBSP
  const cleaned = str
    .replace(/\u00a0/g, " ")
    .replace(/mWh|mAh|Wh/gi, "")
    .trim();

  // If format is 69.993 or 69,993 (3 digits after single separator), treat separator as thousands
  if (/^\d{1,3}([.,\s]\d{3})+$/.test(cleaned)) {
    const digits = cleaned.replace(/[.,\s]/g, "");
    const n = Number.parseInt(digits, 10);
    return Number.isFinite(n) ? n : null;
  }

  const digitsOnly = cleaned.replace(/[,\s]/g, "");
  const num = Number.parseFloat(digitsOnly);
  return Number.isFinite(num) ? Math.round(num) : null;
}

export function normalizeCycleCount(rawCycle, hasUsageHistory = false) {
  if (rawCycle == null || !Number.isFinite(rawCycle) || rawCycle < 0 || rawCycle === 0xffffffff) {
    return { value: null, display: "Not reported by firmware" };
  }
  const intVal = Math.round(rawCycle);
  if (intVal === 0 && hasUsageHistory) {
    return { value: null, display: "Not reported by firmware" };
  }
  return { value: intVal, display: String(intVal) };
}

export function parseIsoDurationSeconds(input) {
  if (!input || typeof input !== "string") return null;
  const trimmed = input.trim();
  if (!trimmed.startsWith("P")) return null;
  const match = trimmed.match(
    /^P(?:(\d+)Y)?(?:(\d+)M)?(?:(\d+)W)?(?:(\d+)D)?(?:T(?:(\d+)H)?(?:(\d+)M)?(?:(\d+(?:\.\d+)?)S)?)?$/
  );
  if (!match) return null;

  const years = Number(match[1] || 0);
  const months = Number(match[2] || 0);
  const weeks = Number(match[3] || 0);
  const days = Number(match[4] || 0);
  const hours = Number(match[5] || 0);
  const mins = Number(match[6] || 0);
  const secs = Number(match[7] || 0);

  return Math.round(
    ((years * 365 + months * 30 + weeks * 7 + days) * 86400) +
      hours * 3600 +
      mins * 60 +
      secs
  );
}

export function formatDuration(seconds) {
  if (!Number.isFinite(seconds) || seconds <= 0) return "—";
  const hrs = Math.floor(seconds / 3600);
  const mins = Math.floor((seconds % 3600) / 60);
  if (hrs > 0) return `${hrs}h ${mins}m`;
  return `${mins}m`;
}
